//! Write-time validation: a [`CommitGuard`] that validates the post-state of every
//! commit against a shapes graph, configured per dataset in `<db>/validation.json`.
//!
//! * `reject`: a commit that would leave results at or above the threshold is not
//!   written (the store reports [`sparkles_core::Error::Rejected`]).
//! * `warn`: the commit is written; its receipt carries the findings.
//!
//! Enabling `reject` requires the current data to pass, and every later commit is
//! validated, so a committed head never has blocking results: judging the post-state
//! alone is then the same as judging what the write added. With `baseline:
//! "grandfather"`, `reject` may be enabled on data that does not pass, and a write is
//! judged by the blocking results it introduces.
//!
//! The guard knows the exact result counts of the head (after a full validation, kept
//! up to date by every validated write and persisted in `validation-status.json`). A
//! write then validates only the focus nodes whose results it can change
//! ([`crate::incremental`]) in the states before and after it: the counts move by the
//! difference, and the decision is the one a full validation would make. It falls back
//! to a full validation when the state of the head is unknown, the shapes change,
//! `rdfs:subClassOf` changes while shapes read classes, the write is a bulk rebuild, or
//! too many focus nodes are affected. A disconnected SPARQL pattern can invalidate
//! all targets of its shape when a matching triple changes.

use crate::data::DataGraph;
use crate::incremental::{Fallback, Model, Tuning};
use crate::shapes::GraphShapesError;
use crate::validate::{Sel, ShapeRun, validate_selected};
use crate::{
    PropertyPath, Shapes, ShapesSyntax, ValidateOptions, ValidationReport, ValidationResult,
};
use anyhow::{Context, Result, anyhow, bail};
use oxrdf::{NamedNode, Term};
use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sparkles_core::commit::{CommitInfo, CommitKind};
pub use sparkles_core::guard::config::{
    Baseline, BaselinePolicy, CONFIG_FILE, CheckRecord, Counters, DataGraphSel, STATUS_FILE,
};
use sparkles_core::guard::config::{
    INFERRED_GRAPH as INFERRED, StatusFile, sha256_hex, write_atomic,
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
use sparkles_core::sparql::ctx::{DEFAULT_GRAPH_IRI, UNION_GRAPH_IRI};
use sparkles_core::store::{Snapshot, Store};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// A shapes file copied into the database directory.
pub const SHAPES_FILE: &str = sparkles_core::guard::config::SHACL_SHAPES_FILE;

/// Write-time SHACL validation of one dataset (`validation.json`, format 2 with
/// `"language": "shacl"`; format 1 files, without `language`, are read too).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ValidationConfig {
    #[serde(default = "one")]
    pub format: u32,
    /// format 2: `shacl` (format 1 files have none)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<GuardLanguage>,
    pub mode: GuardMode,
    pub shapes: ShapesSource,
    #[serde(default)]
    pub data_graph: DataGraphSel,
    #[serde(default)]
    pub include_inferences: bool,
    #[serde(default = "violation")]
    pub threshold: Severity,
    /// `strict` (the default) or `grandfather`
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

fn one() -> u32 {
    1
}
fn violation() -> Severity {
    Severity::Violation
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

/// Where the shapes come from: named graphs of the dataset (read from the state being
/// validated, so changes to them are validated too), a file copied into the database, or
/// both, merged into one shapes graph.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShapesSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphs: Option<Vec<String>>,
    /// `validation-shapes.ttl` (set by the server when shapes are given inline)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// informational: where the file came from, and its SHA-256
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// shapes text given when setting the configuration (not stored in the file)
    #[serde(default, skip_serializing)]
    pub inline: Option<String>,
    /// media type of `inline` (default Turtle): an RDF syntax or `text/shaclc`. Shapes
    /// in another syntax than Turtle are stored as Turtle.
    #[serde(default, skip_serializing)]
    pub format: Option<String>,
}

impl ValidationConfig {
    /// Check the fields (not the shapes).
    pub fn check(&self) -> Result<()> {
        if !(1..=2).contains(&self.format) {
            bail!("unknown validation.json format {}", self.format);
        }
        if let Some(l) = self.language
            && l != GuardLanguage::Shacl
        {
            bail!(
                "this is a configuration for write-time {} validation, not SHACL",
                l.title()
            );
        }
        if !(self.timeout_seconds.is_finite() && self.timeout_seconds > 0.0) {
            bail!("timeoutSeconds must be a positive number");
        }
        if !(1..=10_000).contains(&self.report_limit) {
            bail!("reportLimit must be between 1 and 10000");
        }
        if let DataGraphSel::Named(n) = &self.data_graph
            && n != "default"
            && n != "union"
        {
            bail!("dataGraph must be \"default\", \"union\" or a list of graph IRIs");
        }
        let s = &self.shapes;
        if self.mode != GuardMode::Off
            && s.graphs.is_none()
            && s.file.is_none()
            && s.inline.is_none()
        {
            bail!("shapes: give graphs, a file (inline shapes), or both");
        }
        for g in s.graphs.iter().flatten() {
            oxrdf::NamedNode::new(g.as_str()).with_context(|| format!("shapes graph <{g}>"))?;
        }
        Ok(())
    }

    fn shapes_graphs(&self) -> &[String] {
        self.shapes.graphs.as_deref().unwrap_or(&[])
    }

    /// Validation options for this configuration over `snap`, or `None` when the data
    /// graph is a list of graphs none of which exists (nothing to validate).
    fn validate_options(&self, snap: &Snapshot) -> Option<ValidateOptions> {
        let mut o = ValidateOptions {
            exclude_graphs: self.shapes_graphs().to_vec(),
            ..Default::default()
        };
        if self.include_inferences {
            o.extra_graphs.push(INFERRED.into());
        } else {
            o.exclude_graphs.push(INFERRED.into());
        }
        match &self.data_graph {
            DataGraphSel::Named(n) if n == "union" => o.data_graph = Some(UNION_GRAPH_IRI.into()),
            DataGraphSel::Named(_) => {}
            DataGraphSel::Graphs(gs) => {
                let exists = |g: &str| g == DEFAULT_GRAPH_IRI || snap.lookup_iri(g).is_some();
                let mut present = gs.iter().filter(|g| exists(g));
                o.data_graph = Some(present.next()?.clone());
                o.extra_graphs.extend(present.cloned());
            }
        }
        Some(o)
    }

    /// Whether a change to graph `g` can change the validation (data or shapes).
    fn touches(&self, snap: &Snapshot, g: u64) -> (bool, bool) {
        let id = |iri: &str| {
            if iri == DEFAULT_GRAPH_IRI {
                Some(Id::DEFAULT_GRAPH.0)
            } else {
                snap.lookup_iri(iri).map(|i| i.0)
            }
        };
        let shapes = self.shapes_graphs().iter().any(|s| id(s) == Some(g));
        let inferred = id(INFERRED) == Some(g);
        let data = if shapes {
            false
        } else if inferred {
            self.include_inferences
        } else {
            match &self.data_graph {
                DataGraphSel::Named(n) if n == "union" => true,
                DataGraphSel::Named(_) => snap.union_default_graph || g == Id::DEFAULT_GRAPH.0,
                DataGraphSel::Graphs(gs) => gs.iter().any(|x| id(x) == Some(g)),
            }
        };
        (data, shapes)
    }
}

/// Shapes and their incremental analysis, replaced together.
#[derive(Clone)]
struct Loaded {
    shapes: Arc<Shapes>,
    model: Arc<Model>,
    compilation: Arc<crate::validate::Compilation>,
    // GRAPH and dataset clauses may read outside the configured data graph.
    // Their global plans must run even on an entirely out-of-selection write.
    reads_dataset: bool,
}

impl Loaded {
    fn new(shapes: Shapes) -> Loaded {
        let model = Model::new(&shapes);
        Loaded {
            reads_dataset: crate::sparql::check_gate_queries(&shapes, None).is_err(),
            shapes: Arc::new(shapes),
            model: Arc::new(model),
            compilation: Default::default(),
        }
    }
}

/// What the guard knows exactly about the validation of a commit (with the shapes of
/// its [`Loaded`]).
#[derive(Clone, Debug)]
struct Exact {
    commit: u64,
    /// every result, by severity
    counts: SeverityCounts,
    /// the results of the shapes validated in full on every write, by shape (the shapes
    /// missing were not counted on their own since the shapes were loaded)
    per_shape: FxHashMap<usize, SeverityCounts>,
    /// focus nodes by shape at the last full validation
    focus: Arc<Vec<Option<usize>>>,
}

impl ExactState for Exact {
    fn commit(&self) -> u64 {
        self.commit
    }

    fn with_commit(&self, seq: u64) -> Self {
        Self {
            commit: seq,
            ..self.clone()
        }
    }
}

/// A validation and the exact state it leaves.
struct Checked {
    summary: ValidationSummary,
    exact: Exact,
    quality: Option<QualityDelta>,
}

/// `GET /$/validation/{ds}` status.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationStatus {
    pub mode: GuardMode,
    pub shape_count: usize,
    pub baseline: Option<Baseline>,
    pub last_full_millis: Option<u64>,
    pub counters: Counters,
    pub warnings: Vec<String>,
    /// how writes are validated
    pub incremental: IncrementalStatus,
    /// the last validated write
    pub last_check: Option<CheckRecord>,
    /// the last rejected writes, newest first
    pub recent_rejections: Vec<CheckRecord>,
}

/// How the shapes are validated on a write.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IncrementalStatus {
    /// shapes with targets validated on the focus nodes a write affects
    pub local_shapes: usize,
    /// shapes with targets validated in full on every write, and why
    pub full_shapes: Vec<FullShape>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FullShape {
    pub shape: String,
    pub reason: &'static str,
}

struct ShaclEngine {
    cfg: ValidationConfig,
    tuning: RwLock<Tuning>,
    /// the shapes file's triples, when the shapes are graphs and a file: they are merged
    /// with the graphs whenever a write changes them
    file_shapes: Option<Arc<oxrdf::Graph>>,
}

/// Write-time SHACL validation of one store.
pub struct ShaclGuard {
    inner: GenericCommitGuard<ShaclEngine>,
}

/// The data graph of one state, ready to validate.
struct State {
    data: DataGraph,
    ids: Vec<Id>,
    opts: ValidateOptions,
}

impl ShaclGuard {
    fn new(
        cfg: ValidationConfig,
        loaded: Loaded,
        file_shapes: Option<Arc<oxrdf::Graph>>,
        persist: Option<(PathBuf, String)>,
    ) -> Self {
        let engine = ShaclEngine {
            cfg,
            tuning: RwLock::new(Tuning::default()),
            file_shapes,
        };
        ShaclGuard {
            inner: GenericCommitGuard::new(engine, loaded, persist),
        }
    }

    /// An independent guard for a memory branch, retaining only immutable schema data.
    pub fn fork_for_store(&self, store: &Store) -> Result<Arc<Self>> {
        let fork = self.fork_detached(&store.snapshot())?;
        store.set_guard(Some(fork.clone()));
        store.set_guard_required(true);
        Ok(fork)
    }

    #[doc(hidden)]
    pub fn fork_detached(&self, snap: &Snapshot) -> Result<Arc<Self>> {
        let eng = self.inner.engine();
        let loaded = if let Some(graphs) = &eng.cfg.shapes.graphs {
            Loaded::new(Shapes::from_store_graphs_with(
                snap,
                graphs,
                eng.file_shapes.as_deref(),
            )?)
        } else {
            self.inner.model()
        };
        let engine = ShaclEngine {
            cfg: eng.cfg.clone(),
            tuning: RwLock::new(*eng.tuning.read()),
            file_shapes: eng.file_shapes.clone(),
        };
        let inner = self.inner.fork_with(engine, loaded);
        if let Some(q) = self.inner.quality() {
            let fork = q.fork(snap.commit);
            inner.attach_quality(Arc::new(fork), &self.quality_config());
        }
        Ok(Arc::new(Self { inner }))
    }

    pub fn config(&self) -> &ValidationConfig {
        &self.inner.engine().cfg
    }

    /// The shapes every write is validated against now. They are read again when a
    /// write changes a shapes graph.
    pub fn shapes(&self) -> Arc<Shapes> {
        self.inner.model().shapes
    }

    /// The data graph a validation of `snap` reads under this guard's configuration, as
    /// validation options (no limits set): `None` when the configuration lists data
    /// graphs none of which exists in `snap`.
    pub fn data_graph_options(&self, snap: &Snapshot) -> Option<ValidateOptions> {
        self.config().validate_options(snap)
    }

    /// The limits past which a write is validated in full.
    pub fn tuning(&self) -> Tuning {
        *self.inner.engine().tuning.read()
    }

    /// Change the limits past which a write is validated in full (for tests and
    /// benchmarks).
    #[doc(hidden)]
    pub fn set_tuning(&self, t: Tuning) {
        *self.inner.engine().tuning.write() = t;
    }

    pub fn status(&self) -> ValidationStatus {
        let loaded = self.inner.model();
        let shape_count = loaded.shapes.len();
        let last = self.inner.last_full_millis();
        let mut warnings = Vec::new();
        if shape_count == 0 {
            warnings.push("the shapes graph has no shapes".to_string());
        }
        if let Some(ms) = last
            && ms > 1000
        {
            warnings.push(format!(
                "full validation took {ms} ms; writes that are not validated incrementally wait for it"
            ));
        }
        let full_shapes: Vec<FullShape> = loaded
            .model
            .global()
            .map(|(si, f)| FullShape {
                shape: loaded.shapes.shapes()[si].node.to_string(),
                reason: f.name(),
            })
            .collect();
        let validated = (0..shape_count)
            .filter(|&si| loaded.model.validated(si))
            .count();
        ValidationStatus {
            mode: self.config().mode,
            shape_count,
            baseline: self.inner.baseline(),
            last_full_millis: last,
            counters: self.inner.counters(),
            warnings,
            incremental: IncrementalStatus {
                local_shapes: validated - full_shapes.len(),
                full_shapes,
            },
            last_check: self.inner.history().last(),
            recent_rejections: self.inner.history().rejected(),
        }
    }
}

impl ShaclEngine {
    fn grandfather(&self) -> bool {
        self.cfg.baseline == BaselinePolicy::Grandfather
    }

    fn deadline(&self, t0: Instant, o: &WriteOptions) -> Instant {
        generic::deadline(self.cfg.timeout_seconds, t0, o)
    }

    fn limit(&self, o: &WriteOptions) -> usize {
        generic::report_limit(self.cfg.report_limit, o)
    }

    /// The data graph of `snap` (`None`: none of the listed data graphs exists).
    fn state(
        &self,
        snap: &Arc<Snapshot>,
        shapes: &Shapes,
        o: &WriteOptions,
    ) -> sparkles_core::Result<Option<State>> {
        self.state_reusing(snap, shapes, o, None)
    }

    /// [`Self::state`], reusing the term mapping of `other`, the other state of the same
    /// write under the same shapes, for the terms both snapshots have.
    fn state_reusing(
        &self,
        snap: &Arc<Snapshot>,
        shapes: &Shapes,
        o: &WriteOptions,
        other: Option<&State>,
    ) -> sparkles_core::Result<Option<State>> {
        let Some(mut vo) = self.cfg.validate_options(snap) else {
            return Ok(None);
        };
        vo.cancellation =
            crate::validate::merge_cancellation(o.cancel.as_ref(), o.cancellation.as_ref());
        vo.deadline = o.deadline;
        let (data, ids) = match other {
            Some(other) => DataGraph::new_reusing(
                snap.clone(),
                vo.data_graph.as_deref(),
                &vo.extra_graphs,
                &vo.exclude_graphs,
                shapes,
                (&other.data.snap, &other.ids),
                || o.check(),
            ),
            None => DataGraph::new_checked(
                snap.clone(),
                vo.data_graph.as_deref(),
                &vo.extra_graphs,
                &vo.exclude_graphs,
                shapes,
                || o.check(),
            ),
        }
        .map_err(engine_error)?;
        Ok(Some(State {
            data,
            ids,
            opts: vo,
        }))
    }

    /// Validate the shapes on the focus nodes `sel` picks in one state.
    fn run(
        st: Option<&mut State>,
        loaded: &Loaded,
        sel: &[Sel],
        ids_of: Option<&Snapshot>,
        deadline: Instant,
    ) -> sparkles_core::Result<Vec<ShapeRun>> {
        let shapes = &loaded.shapes;
        match st {
            None => Ok((0..shapes.len()).map(|_| ShapeRun::default()).collect()),
            Some(st) => {
                st.opts.timeout = None;
                st.opts.deadline = st.opts.deadline.into_iter().chain([deadline]).min();
                validate_selected(
                    &mut st.data,
                    &st.ids,
                    shapes,
                    &st.opts,
                    sel,
                    ids_of,
                    Some(&loaded.compilation),
                )
                .map_err(engine_error)
            }
        }
    }

    /// Validate all of `view` with `loaded`. In grandfather mode, `before` (the state
    /// before the write, with the shapes it had) is validated too, and the results
    /// `view` adds decide. Initial installation establishes a baseline; an unparseable
    /// bypassed pre-schema instead leaves post-state blocking results unproven.
    #[allow(clippy::too_many_arguments)]
    fn full(
        &self,
        view: &Arc<Snapshot>,
        loaded: &Loaded,
        before: Before<'_, Loaded>,
        o: &WriteOptions,
        reason: Option<Fallback>,
        commit: u64,
        deadline: Option<Instant>,
        record_full: impl FnOnce(u64),
    ) -> sparkles_core::Result<Checked> {
        let t0 = Instant::now();
        let deadline = deadline.unwrap_or_else(|| self.deadline(t0, o));
        let shapes = &loaded.shapes;
        let mut post = self.state(view, shapes, o)?;
        let runs = Self::run(
            post.as_mut(),
            loaded,
            &vec![Sel::All; shapes.len()],
            None,
            deadline,
        )?;
        let pre = match before {
            Before::Known(base, old) if self.grandfather() => {
                let mut st = self.state(base, &old.shapes, o)?;
                let runs = Self::run(
                    st.as_mut(),
                    old,
                    &vec![Sel::All; old.shapes.len()],
                    None,
                    deadline,
                )?;
                Some(runs.into_iter().flat_map(|r| r.results).collect::<Vec<_>>())
            }
            _ => None,
        };
        let mut focus = vec![None; shapes.len()];
        let mut per_shape = FxHashMap::default();
        let mut counts = SeverityCounts::default();
        let mut focus_total = 0u64;
        for (si, r) in runs.iter().enumerate() {
            if !loaded.model.validated(si) {
                continue;
            }
            let c = counts_of(&r.results);
            add(&mut counts, &c);
            focus[si] = Some(r.focus);
            focus_total += r.focus as u64;
        }
        for (si, _) in loaded.model.global() {
            per_shape.insert(si, counts_of(&runs[si].results));
        }
        let quality = self.records(o).then(|| {
            let mut after = Collector::default();
            for (si, r) in runs.iter().enumerate() {
                collect_quality(&mut after, shapes, si, &r.results, true);
            }
            QualityDelta {
                full: true,
                after: after.finish(),
                ..Default::default()
            }
        });
        let listed: Vec<ValidationResult> = runs.into_iter().flat_map(|r| r.results).collect();
        let introduced = self.grandfather().then(|| match &pre {
            Some(pre) => new_blocking(&listed, pre, self.cfg.threshold),
            None if matches!(before, Before::Unproven) => {
                new_blocking(&listed, &[], self.cfg.threshold)
            }
            None => vec![false; listed.len()],
        });
        let ms = t0.elapsed().as_millis() as u64;
        record_full(ms);
        let summary = summarize(
            &self.cfg,
            listed,
            introduced,
            counts,
            self.limit(o),
            ms,
            Strategy::Full,
            reason,
            focus_total,
        );
        Ok(Checked {
            summary,
            exact: Exact {
                commit,
                counts,
                per_shape,
                focus: Arc::new(focus),
            },
            quality,
        })
    }

    /// Whether the results of a write go into the quality record.
    fn records(&self, o: &WriteOptions) -> bool {
        self.cfg.record && o.dry_run.is_none()
    }

    /// Validate the focus nodes the changed triples can affect, in the states before
    /// and after the write, and move the counts of `exact` by the difference; or say
    /// why the write must be validated in full.
    fn incremental(
        &self,
        c: &Candidate<'_>,
        loaded: &Loaded,
        exact: Exact,
        changes: &[[Id; 3]],
        t0: Instant,
        deadline: Instant,
    ) -> sparkles_core::Result<Result<Checked, Fallback>> {
        let (shapes, model) = (&loaded.shapes, &loaded.model);
        let base = Arc::new(c.base.clone());
        let mut post = self.state(&c.view, shapes, c.opts)?;
        let mut pre = self.state_reusing(&base, shapes, c.opts, post.as_ref())?;
        let tuning = *self.tuning.read();
        let controls = ValidateOptions {
            deadline: Some(deadline),
            cancellation: crate::validate::merge_cancellation(
                c.opts.cancel.as_ref(),
                c.opts.cancellation.as_ref(),
            ),
            ..Default::default()
        };
        let mut extra;
        let mut changes = changes;
        if model.uses_classes() {
            match class_changes(
                &c.view,
                [post.as_ref(), pre.as_ref()],
                changes,
                &tuning,
                &controls,
            )? {
                Some(more) if !more.is_empty() => {
                    extra = changes.to_vec();
                    extra.extend(more);
                    changes = &extra;
                }
                Some(_) => {}
                None => return Ok(Err(Fallback::Subclass)),
            }
        }
        let affected = model
            .affected_sparse(
                &c.view,
                [
                    post.as_ref().map(|s| &s.data),
                    pre.as_ref().map(|s| &s.data),
                ],
                changes,
                &tuning,
                &exact.focus,
                Some(&controls),
            )
            .map_err(engine_error)?;
        let affected = match affected {
            Ok(a) => a,
            Err(f) => return Ok(Err(f)),
        };
        // Both graphs were necessary for discovery. An exact empty
        // baseline has no results at any severity to subtract or match.
        let empty = exact.counts == SeverityCounts::default();
        let mut selected = std::collections::BTreeMap::new();
        let mut fallback = None;
        // the results before and after the write, and the shapes whose results before it
        // the record has
        let mut quality = self
            .records(c.opts)
            .then(|| (Collector::default(), Collector::default(), Vec::new()));
        for (si, f) in model.global() {
            // the record finds the results before the write by the shape's name
            let named = matches!(shapes.shapes()[si].node, Term::NamedNode(_));
            let stored = if self.grandfather() || (quality.is_some() && !named) {
                None
            } else {
                exact.per_shape.get(&si).copied()
            };
            selected.insert(si, (Sel::All, stored));
            fallback.get_or_insert(f);
        }
        for (si, nodes) in affected {
            if let Some(nodes) = nodes {
                selected.insert(si, (Sel::Nodes(nodes), None));
            } else if model.validated(si) && !selected.contains_key(&si) {
                selected.insert(si, (Sel::All, None));
                fallback.get_or_insert(Fallback::Sparql);
            }
        }
        let run = |st: Option<&mut State>,
                   selection: Vec<(usize, Sel)>,
                   after: Option<&Snapshot>|
         -> sparkles_core::Result<Vec<ShapeRun>> {
            let Some(st) = st else {
                return Ok((0..selection.len()).map(|_| ShapeRun::default()).collect());
            };
            st.opts.timeout = None;
            st.opts.deadline = st.opts.deadline.into_iter().chain([deadline]).min();
            crate::validate::validate_sparse(
                &mut st.data,
                &st.ids,
                shapes,
                &st.opts,
                selection,
                after,
                &loaded.compilation,
            )
            .map_err(engine_error)
        };
        if empty {
            pre = None;
        }
        let post_runs = run(
            post.as_mut(),
            selected
                .iter_mut()
                .map(|(&si, (s, _))| {
                    // With no before results only the selection kind is
                    // needed later. Move the focus lists into the engine.
                    let sel = if empty && let Sel::Nodes(nodes) = s {
                        Sel::Nodes(std::mem::take(nodes))
                    } else {
                        s.clone()
                    };
                    (si, sel)
                })
                .collect(),
            None,
        )?;
        let pre_runs = if empty {
            Vec::new()
        } else {
            run(
                pre.as_mut(),
                selected
                    .iter()
                    .filter(|(_, (_, stored))| stored.is_none())
                    .map(|(&si, (s, _))| (si, s.clone()))
                    .collect(),
                Some(&c.view),
            )?
        };
        let mut before_runs = pre_runs.iter();
        let mut counts = exact.counts;
        let mut per_shape = exact.per_shape;
        let mut focus = 0u64;
        for ((si, (sel, stored)), run) in selected.into_iter().zip(&post_runs) {
            let after = counts_of(&run.results);
            if let Some((_, q, _)) = &mut quality {
                collect_quality(q, shapes, si, &run.results, true);
            }
            let before = if empty {
                SeverityCounts::default()
            } else if let Some(stored) = stored {
                if let Some((_, _, roots)) = &mut quality {
                    roots.push(root_name(shapes, si));
                }
                stored
            } else {
                let pre = &before_runs.next().expect("pre selection").results;
                if let Some((q, _, _)) = &mut quality {
                    collect_quality(q, shapes, si, pre, false);
                }
                counts_of(pre)
            };
            add(&mut counts, &after);
            if !sub(&mut counts, &before) {
                return Ok(Err(Fallback::Baseline));
            }
            if matches!(sel, Sel::All) {
                per_shape.insert(si, after);
            }
            focus += run.focus as u64;
        }
        let listed: Vec<ValidationResult> = post_runs.into_iter().flat_map(|r| r.results).collect();
        let introduced = self.grandfather().then(|| {
            let pre: Vec<ValidationResult> = pre_runs.into_iter().flat_map(|r| r.results).collect();
            new_blocking(&listed, &pre, self.cfg.threshold)
        });
        let summary = summarize(
            &self.cfg,
            listed,
            introduced,
            counts,
            self.limit(c.opts),
            t0.elapsed().as_millis() as u64,
            Strategy::Incremental,
            fallback,
            focus,
        );
        Ok(Ok(Checked {
            summary,
            exact: Exact {
                commit: c.base.commit + 1,
                counts,
                per_shape,
                focus: exact.focus,
            },
            quality: quality.map(|(before, after, roots)| QualityDelta {
                full: false,
                before: before.finish(),
                roots,
                after: after.finish(),
            }),
        }))
    }

    /// Validate a write to the data graph with unchanged shapes: incrementally when the
    /// guard knows the state of the head exactly, in full otherwise.
    fn check_data(
        &self,
        c: &Candidate<'_>,
        loaded: &Loaded,
        exact: Option<Exact>,
        ctx: &EvalContext<'_>,
    ) -> sparkles_core::Result<Checked> {
        let seq = ctx.seq();
        let t0 = Instant::now();
        let deadline = self.deadline(t0, c.opts);
        let base = Arc::new(c.base.clone());
        let full = |reason| {
            self.full(
                &c.view,
                loaded,
                Before::Known(&base, loaded),
                c.opts,
                Some(reason),
                seq,
                Some(deadline),
                |ms| ctx.record_full_millis(ms),
            )
        };
        let Changes::Log(log) = c.changes else {
            return full(Fallback::Bulk);
        };
        let Some(exact) = exact else {
            return full(Fallback::Baseline);
        };
        if self.cfg.mode == GuardMode::Reject
            && !self.grandfather()
            && blocking_of(&exact.counts, self.cfg.threshold) > 0
        {
            // strict: the report must show the results that block every write
            return full(Fallback::Baseline);
        }
        // Scope before grouping. In particular, the other half of a move
        // may lie outside the data graph. Never keep a partial change set.
        let limit = self.tuning.read().max_visit;
        let mut graph = None;
        let mut selected = Vec::new();
        for &(op, q) in log {
            c.opts.check()?;
            if graph.is_none_or(|(id, _)| id != q[3]) {
                graph = Some((q[3], self.cfg.touches(&c.view, q[3].0).0));
            }
            if matches!(graph, Some((_, true))) {
                if selected.len() == limit {
                    drop(selected);
                    return full(Fallback::Budget);
                }
                selected.push((q, op == 1));
            }
        }
        let mut changes = Vec::new();
        for group in crate::incremental::graph_changes(&mut selected) {
            c.opts.check()?;
            let ([s, p, o, _], _) = group[0];
            changes.push([s, p, o]);
        }
        drop(selected);
        match self.incremental(c, loaded, exact, &changes, t0, deadline)? {
            Ok(checked) => Ok(checked),
            Err(f) => full(f),
        }
    }

    /// Whether the changed data triples of a write touch a predicate some shape reads.
    fn reads_changes(&self, c: &Candidate<'_>, loaded: &Loaded) -> sparkles_core::Result<bool> {
        let Changes::Log(log) = c.changes else {
            return Ok(true);
        };
        let mut graph = None;
        for (_, q) in log.iter() {
            c.opts.check()?;
            if graph.is_none_or(|(id, _)| id != q[3]) {
                graph = Some((q[3], self.cfg.touches(&c.view, q[3].0).0));
            }
            if matches!(graph, Some((_, true))) && loaded.model.reads_predicate(&c.view, q[1])? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl GuardEngine for ShaclEngine {
    type Model = Loaded;
    type Exact = Exact;
    type Extra = ();

    const LANGUAGE: GuardLanguage = GuardLanguage::Shacl;
    const SPECULATIVE: bool = true;

    fn mode(&self) -> GuardMode {
        self.cfg.mode
    }

    fn threshold(&self) -> Severity {
        self.cfg.threshold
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

    fn skip_extra(&self) -> Self::Extra {}

    fn evaluate(
        &self,
        c: &Candidate<'_>,
        ctx: &EvalContext<'_>,
        loaded: &Loaded,
        base_baseline: Option<&Baseline>,
        base_exact: Option<Exact>,
    ) -> sparkles_core::Result<CheckAction<Loaded, Exact, ()>> {
        let focus_deadline = c
            .opts
            .preview_focus
            .as_ref()
            .map(|_| ctx.deadline(Instant::now(), c.opts));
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
        // relevance: a write that touches neither the data graph nor the shapes cannot
        // change the report
        let (mut data, mut shapes_changed) = (selection_changed, false);
        // Relevance needs two bits, even for a bulk rebuild. Avoid
        // collecting and sorting one graph ID per changed quad.
        let changes = match c.changes {
            Changes::Log(log) => Some((log, &[][..])),
            Changes::Rebuilt { log, bulk } => Some((log, bulk)),
            Changes::Unknown => None,
        };
        if let Some((log, bulk)) = changes {
            let mut previous = None;
            for q in log.iter().map(|(_, q)| q).chain(bulk) {
                c.opts.check()?;
                if previous == Some(q[3]) {
                    continue;
                }
                previous = Some(q[3]);
                let (d, s) = self.cfg.touches(&c.view, q[3].0);
                data |= d;
                shapes_changed |= s;
                if data && (shapes_changed || self.cfg.shapes_graphs().is_empty()) {
                    break;
                }
            }
        } else {
            (data, shapes_changed) = (true, !self.cfg.shapes_graphs().is_empty());
        }
        if !data && !shapes_changed && !loaded.reads_dataset {
            return Ok(CheckAction::Skipped);
        }
        let unknown = base_baseline.is_none_or(|b| b.conforms.is_none());
        let refresh = unknown && !self.cfg.shapes_graphs().is_empty();
        let (checked, new_loaded) = if shapes_changed || refresh {
            // A bypass or unknown base invalidates the cached graph-backed schema too.
            // Refreshed shapes stay with this sequence until successful publication.
            let new = match Shapes::from_store_graphs_classified(
                &c.view,
                self.cfg.shapes_graphs(),
                self.file_shapes.as_deref(),
            ) {
                Ok(s) => Loaded::new(s),
                Err(GraphShapesError::Read(e)) => return Err(engine_error(e)),
                Err(GraphShapesError::Parse(e)) => {
                    return Ok(CheckAction::ShapesError(format!("{e:#}")));
                }
            };
            let base = Arc::new(c.base.clone());
            let pre_loaded = if refresh && shapes_changed && self.grandfather() {
                Some(
                    match Shapes::from_store_graphs_classified(
                        &base,
                        self.cfg.shapes_graphs(),
                        self.file_shapes.as_deref(),
                    ) {
                        Ok(shapes) => Ok(Loaded::new(shapes)),
                        // Only a parse failure permits conservative post-state comparison.
                        Err(GraphShapesError::Parse(_)) => Err(()),
                        Err(GraphShapesError::Read(e)) => return Err(engine_error(e)),
                    },
                )
            } else {
                None
            };
            let before = match &pre_loaded {
                Some(Ok(old)) => Before::Known(&base, old),
                Some(Err(())) => Before::Unproven,
                None => Before::Known(
                    &base,
                    if refresh && !shapes_changed {
                        &new
                    } else {
                        loaded
                    },
                ),
            };
            let checked = self.full(
                &c.view,
                &new,
                before,
                c.opts,
                // a load from sources may have changed anything, the shapes included
                Some(if shapes_changed {
                    match c.changes {
                        Changes::Unknown => Fallback::Bulk,
                        _ => Fallback::Shapes,
                    }
                } else {
                    Fallback::Baseline
                }),
                ctx.seq(),
                None,
                |ms| ctx.record_full_millis(ms),
            )?;
            (checked, Some(new))
        } else {
            let base_exact = base_exact.filter(|_| !selection_changed);
            // a write no shape can read: with the state of the head known, it carries over
            if base_exact.is_some() && !loaded.reads_dataset && !self.reads_changes(c, loaded)? {
                return Ok(CheckAction::Skipped);
            }
            (self.check_data(c, loaded, base_exact, ctx)?, None)
        };
        let mut summary = checked.summary;
        // The normal guard decision and incremental counts stay intact. Use
        // the candidate's dictionary and shapes before rollback releases them.
        if c.opts.dry_run.is_some()
            && let (Some(nodes), Some(deadline)) = (&c.opts.preview_focus, focus_deadline)
            && let Some(mut options) = self.cfg.validate_options(&c.view)
        {
            options.deadline = Some(deadline);
            options.cancellation = crate::validate::merge_cancellation(
                c.opts.cancel.as_ref(),
                c.opts.cancellation.as_ref(),
            );
            options.max_results = Some(ctx.limit(c.opts));
            options.parallel = false;
            let shapes = &new_loaded.as_ref().unwrap_or(loaded).shapes;
            let report =
                crate::validate_nodes(&c.view, shapes, nodes, &options).map_err(engine_error)?;
            let mut focused = crate::report::to_json(&report);
            focused["nodes"] = nodes
                .iter()
                .map(sparkles_core::sparql::results::term_json)
                .collect();
            summary.focused = Some(Box::new(focused));
        }
        Ok(CheckAction::Checked(Box::new(GuardCheck {
            summary,
            exact: Some(checked.exact),
            model: new_loaded,
            extra: (),
            quality: checked.quality.filter(|_| ctx.records()).map(Box::new),
        })))
    }
}

/// A changed `rdfs:subClassOf` edge `(s, rdfs:subClassOf, o)` changes which classes
/// have the instances of `s` (and of its subclasses) as instances, and nothing else that
/// `sh:class` and class targets read. Those instances, in the states before and after
/// the write, are returned as changed `rdf:type` edges `(x, rdf:type, s)`, so the
/// shapes that read their types validate them. An instance of several changed classes
/// gets an edge for each: the dispatch reaches the class targets above `s` alone, so an
/// edge for one changed class does not stand for another. The tuning's `max_visit`
/// limits emitted pairs and bounds the work of both instance traversals.
fn class_changes(
    view: &Snapshot,
    states: [Option<&State>; 2],
    changes: &[[Id; 3]],
    tuning: &Tuning,
    controls: &ValidateOptions,
) -> sparkles_core::Result<Option<Vec<[Id; 3]>>> {
    let Some(sub) = view.lookup_iri(crate::vocab::rdfs::SUB_CLASS_OF.as_str()) else {
        return Ok(Some(Vec::new()));
    };
    let ty = view
        .lookup_iri(crate::vocab::rdf::TYPE.as_str())
        .unwrap_or(Id::UNDEF);
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    use crate::incremental::bounded::{Work, instances_visit};
    use sparkles_core::error::{Budget, BudgetKind, Error};
    let mut work = Work::reverse(controls, tuning.max_visit);
    for &[s, p, _] in changes {
        work.check()?;
        if p != sub {
            continue;
        }
        for st in states.iter().flatten() {
            let result = instances_visit(&st.data, s, &mut work, &mut |x, work| {
                if !seen.contains(&(x, s)) {
                    if out.len() == tuning.max_visit {
                        return Err(Error::BudgetExceeded(Budget {
                            kind: BudgetKind::ValidationWork,
                            limit: tuning.max_visit as u64,
                            requested: (out.len() as u64).saturating_add(1),
                        }));
                    }
                    work.charge()?;
                    seen.insert((x, s));
                    out.push([x, ty, s]);
                }
                Ok(())
            });
            match result {
                Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ValidationWork => {
                    return Ok(None);
                }
                other => other?,
            }
        }
    }
    Ok(Some(out))
}

/// An error of the validation engine as a store error.
fn engine_error(e: anyhow::Error) -> sparkles_core::Error {
    let msg = format!("{e:#}");
    match e.downcast::<sparkles_core::Error>() {
        Ok(e) => e,
        Err(_) if msg.contains("timed out") => sparkles_core::Error::Timeout,
        Err(_) if msg.contains("cancel") => sparkles_core::Error::Cancelled,
        Err(_) => sparkles_core::Error::Invalid(format!("SHACL validation failed: {msg}")),
    }
}

/// The rank of a `sh:severity` IRI. An IRI outside SHACL's severities ranks as a
/// violation, so that it fails closed.
pub fn severity_of(iri: &str) -> Severity {
    match iri {
        "http://www.w3.org/ns/shacl#Warning" => Severity::Warning,
        "http://www.w3.org/ns/shacl#Info" => Severity::Info,
        // SHACL 1.2 sh:Debug / sh:Trace rank below Info; any other IRI fails closed
        "http://www.w3.org/ns/shacl#Debug" | "http://www.w3.org/ns/shacl#Trace" => Severity::Info,
        _ => Severity::Violation,
    }
}

fn counts_of(results: &[ValidationResult]) -> SeverityCounts {
    let mut c = SeverityCounts::default();
    for r in results {
        match severity_of(r.severity.as_str()) {
            Severity::Violation => c.violation += 1,
            Severity::Warning => c.warning += 1,
            Severity::Info => c.info += 1,
        }
    }
    c
}

fn add(a: &mut SeverityCounts, b: &SeverityCounts) {
    a.violation += b.violation;
    a.warning += b.warning;
    a.info += b.info;
}

/// `a -= b`; `false` (and `a` unchanged) when `b` does not fit.
fn sub(a: &mut SeverityCounts, b: &SeverityCounts) -> bool {
    if b.violation > a.violation || b.warning > a.warning || b.info > a.info {
        return false;
    }
    a.violation -= b.violation;
    a.warning -= b.warning;
    a.info -= b.info;
    true
}

/// The results at or above `threshold`.
fn blocking_of(c: &SeverityCounts, threshold: Severity) -> u64 {
    match threshold {
        Severity::Violation => c.violation,
        Severity::Warning => c.violation + c.warning,
        Severity::Info => c.violation + c.warning + c.info,
    }
}

/// What identifies a result across states (its messages aside).
type ResultKey = (
    Term,
    Option<PropertyPath>,
    Option<Term>,
    Term,
    NamedNode,
    Option<Term>,
);

fn key(r: &ValidationResult) -> ResultKey {
    (
        r.focus_node.clone(),
        r.result_path.clone(),
        r.value.clone(),
        r.source_shape.clone(),
        r.source_constraint_component.clone(),
        r.source_constraint.clone(),
    )
}

/// The name of a shape with targets, empty when it is anonymous: the labels a parser
/// gives anonymous shapes differ from one start to the next.
fn root_name(shapes: &Shapes, si: usize) -> String {
    match &shapes.shapes()[si].node {
        Term::NamedNode(n) => n.as_str().to_string(),
        _ => String::new(),
    }
}

/// Add the results of shape `si` for the quality record, with their JSON when `full`. The
/// key has the fields of [`ResultKey`] and the severity, with an anonymous shape or
/// constraint left to the shape with targets, the component and the path. Two anonymous
/// shapes that differ in nothing else have equal results, which the record counts.
fn collect_quality(
    out: &mut Collector,
    shapes: &Shapes,
    si: usize,
    results: &[ValidationResult],
    full: bool,
) {
    let root: Arc<str> = root_name(shapes, si).into();
    for r in results {
        let named = |t: &Term| match t {
            Term::NamedNode(n) => Some(n.as_str().to_string()),
            _ => None,
        };
        let shape = named(&r.source_shape);
        let path = r.result_path.as_ref().map(|p| match p {
            PropertyPath::Predicate(n) => n.as_str().to_string(),
            p => p.to_string(),
        });
        let focus = r.focus_node.to_string();
        let value = r.value.as_ref().map(ToString::to_string);
        let constraint = r.source_constraint.as_ref().and_then(named);
        let component = r.source_constraint_component.as_str();
        let key = result_key(&[
            Some("shacl"),
            Some(&root),
            Some(&focus),
            path.as_deref(),
            value.as_deref(),
            shape.as_deref(),
            Some(component),
            constraint.as_deref(),
            Some(r.severity.as_str()),
        ]);
        let result = QualityResult {
            key,
            group: Arc::new(Group {
                shape: shape.unwrap_or_else(|| root.to_string()),
                component: component.to_string(),
                path,
            }),
            root: root.clone(),
            severity: severity_of(r.severity.as_str()),
            focus,
            json: String::new(),
        };
        out.push(result, || {
            if full {
                crate::report::result_json(r).to_string()
            } else {
                String::new()
            }
        });
    }
}

/// For each result of `after`: whether it is blocking and not among `before` (results
/// are matched as a multiset).
fn new_blocking(
    after: &[ValidationResult],
    before: &[ValidationResult],
    threshold: Severity,
) -> Vec<bool> {
    generic::new_blocking_multiset(
        after,
        before,
        key,
        |_| true,
        |r| severity_of(r.severity.as_str()) >= threshold,
    )
}

/// Rank and bound the results listed, and decide under `cfg` with the exact counts of
/// the state (`introduced`: grandfather mode, which listed results are new and block).
#[allow(clippy::too_many_arguments)]
fn summarize(
    cfg: &ValidationConfig,
    listed: Vec<ValidationResult>,
    introduced: Option<Vec<bool>>,
    counts: SeverityCounts,
    limit: usize,
    millis: u64,
    strategy: Strategy,
    fallback: Option<Fallback>,
    focus_nodes: u64,
) -> ValidationSummary {
    let introduced_n = introduced
        .as_ref()
        .map(|v| v.iter().filter(|x| **x).count() as u64);
    let n = listed.len();
    let mut ranked: Vec<(bool, Severity, String, String, ValidationResult)> = listed
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            (
                introduced.as_ref().is_some_and(|v| v[i]),
                severity_of(r.severity.as_str()),
                r.source_shape.to_string(),
                r.focus_node.to_string(),
                r,
            )
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    let blocking = blocking_of(&counts, cfg.threshold);
    let total = counts.violation + counts.warning + counts.info;
    let kept: Vec<ValidationResult> = ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, _, _, r)| r)
        .collect();
    let status = generic::decide_status(cfg.mode, blocking, introduced_n);
    let report_turtle = (status == GuardStatus::Rejected).then(|| {
        ValidationReport {
            conforms: total == 0,
            results: kept.clone(),
        }
        .to_turtle()
    });
    ValidationSummary {
        language: GuardLanguage::Shacl,
        status,
        mode: cfg.mode,
        strategy,
        threshold: cfg.threshold,
        conforms: total == 0,
        blocking,
        total,
        by_severity: counts,
        limit,
        truncated: n > limit,
        millis,
        results: kept.iter().map(crate::report::result_json).collect(),
        shapes_error: None,
        introduced: introduced_n,
        focused: None,
        focus_nodes: Some(focus_nodes),
        fallback: fallback.map(|f| f.name().to_string()),
        report_turtle,
        guards: Vec::new(),
    }
}

impl CommitGuard for ShaclGuard {
    fn check(&self, c: &Candidate<'_>) -> sparkles_core::Result<ValidationSummary> {
        self.inner.check(c)
    }

    fn committed(&self, seq: u64) {
        self.inner.committed(seq);
    }

    fn speculative(&self) -> bool {
        self.inner.speculative()
    }

    fn bypassed(&self, seq: u64) {
        self.inner.bypassed(seq);
    }

    fn close(&self, head: &CommitInfo, snapshot: &Snapshot) {
        self.inner.close(head, snapshot);
    }

    fn rekey(&self, old: &Snapshot, new: &Snapshot) {
        self.inner.rekey(old, new);
    }

    fn settings_files(&self) -> sparkles_core::Result<Option<SettingsFiles>> {
        // inline shapes become the copy that a persistent dataset keeps, always in Turtle
        let files = || -> Result<_> {
            let mut cfg = self.config().clone();
            let mut files = Vec::new();
            if let Some(text) = cfg.shapes.inline.take() {
                let syntax = inline_syntax(&cfg)?;
                let text = if syntax == ShapesSyntax::default() {
                    text
                } else {
                    crate::syntax::convert(&text, syntax, ShapesSyntax::default(), None)?
                };
                cfg.shapes.file = Some(SHAPES_FILE.into());
                cfg.shapes.sha256 = Some(sha256_hex(text.as_bytes()));
                cfg.shapes.format = None;
                files.push((SHAPES_FILE.to_string(), text.into_bytes()));
            }
            let config = serde_json::to_vec_pretty(&cfg)?;
            files.insert(0, (CONFIG_FILE.to_string(), config));
            Ok(files)
        };
        files().map(Some).map_err(|e| {
            sparkles_core::Error::invalid(format!("cannot copy the SHACL configuration: {e:#}"))
        })
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }

    fn quality(&self, language: GuardLanguage) -> Option<Arc<QualityLog>> {
        CommitGuard::quality(&self.inner, language)
    }

    fn language(&self) -> GuardLanguage {
        self.inner.language()
    }
}

// ------------------------------------------------------------ configuration ------

/// `validation.json` of a database, if any, and the SHA-256 of the file.
fn read_config_hashed(root: &Path) -> Result<Option<(ValidationConfig, String)>> {
    generic::read_config_hashed(root, |path, bytes| {
        let cfg: ValidationConfig =
            serde_json::from_slice(bytes).with_context(|| format!("{}", path.display()))?;
        cfg.check()?;
        Ok(cfg)
    })
}

/// `validation.json` of a database, if any.
pub fn read_config(root: &Path) -> Result<Option<ValidationConfig>> {
    Ok(read_config_hashed(root)?.map(|(c, _)| c))
}

/// The text and format of a configuration's shapes file (given inline, or the copy in
/// the database); `None` when its shapes are graphs alone.
fn shapes_text(
    cfg: &ValidationConfig,
    root: Option<&Path>,
) -> Result<Option<(String, ShapesSyntax)>> {
    let format = inline_syntax(cfg)?;
    let text = match (&cfg.shapes.inline, &cfg.shapes.file, root) {
        (Some(t), _, _) => t.clone(),
        (None, None, _) if cfg.shapes.graphs.is_some() => return Ok(None),
        (None, _, Some(r)) => std::fs::read_to_string(r.join(SHAPES_FILE))
            .with_context(|| format!("reading {SHAPES_FILE}"))?,
        (None, _, None) => bail!("no shapes given"),
    };
    Ok(Some((text, format)))
}

/// The syntax of a configuration's inline shapes (Turtle without a format).
fn inline_syntax(cfg: &ValidationConfig) -> Result<ShapesSyntax> {
    match cfg.shapes.format.as_deref() {
        None => Ok(ShapesSyntax::default()),
        Some(mt) => ShapesSyntax::from_media_type(mt).ok_or_else(|| {
            anyhow!("shapes: unknown format {mt:?} (an RDF media type or text/shaclc)")
        }),
    }
}

/// The shapes of a configuration over `snap`, and the graph of its shapes file when it
/// also has shapes graphs (merged with them whenever they are read again).
fn load_shapes(
    cfg: &ValidationConfig,
    root: Option<&Path>,
    snap: &Snapshot,
) -> Result<(Shapes, Option<Arc<oxrdf::Graph>>)> {
    let text = shapes_text(cfg, root)?;
    match (&cfg.shapes.graphs, text) {
        (Some(graphs), None) => Ok((Shapes::from_store_graphs(snap, graphs)?, None)),
        (Some(graphs), Some((text, format))) => {
            let file = Arc::new(Shapes::read_graph(&text, format, None)?);
            let shapes = Shapes::from_store_graphs_with(snap, graphs, Some(&file))?;
            Ok((shapes, Some(file)))
        }
        (None, Some((text, format))) => Ok((Shapes::parse(&text, format, None)?, None)),
        (None, None) => bail!("no shapes given"),
    }
}

/// The SHACL shapes of the write-time validation configured for a persistent store, read
/// without installing a guard: its shapes graphs in the store's current state and its
/// shapes file. `None` when the store has no SHACL configuration or validation is off.
pub fn configured_shapes(store: &Store) -> Result<Option<(ValidationConfig, Shapes)>> {
    let Some(root) = store.root() else {
        return Ok(None);
    };
    if sparkles_core::guard::config::config_language(root)? != Some(GuardLanguage::Shacl) {
        return Ok(None);
    }
    let Some(cfg) = read_config(root)? else {
        return Ok(None);
    };
    if cfg.mode == GuardMode::Off {
        return Ok(None);
    }
    let (shapes, _) = load_shapes(&cfg, Some(root), &store.snapshot())?;
    Ok(Some((cfg, shapes)))
}

/// Validate a staged SHACL configuration and its shapes from `dir` without mutating
/// any live store, constructing the candidate [`ShaclGuard`] to verify parsing and
/// compilation before live settings files are replaced (spec F10 §4.6; P1-4).
pub fn validate_staged(dir: &Path, snap: &Snapshot) -> Result<Option<Arc<ShaclGuard>>> {
    let Some((cfg, hash)) = read_config_hashed(dir)? else {
        return Ok(None);
    };
    if cfg.mode == GuardMode::Off {
        return Ok(None);
    }
    let (shapes, file_shapes) = load_shapes(&cfg, Some(dir), snap)?;
    let loaded = Loaded::new(shapes);
    let g = ShaclGuard::new(cfg, loaded, file_shapes, Some((dir.to_path_buf(), hash)));
    Ok(Some(Arc::new(g)))
}

/// Install the guard of a persistent store from its `validation.json` (after
/// [`Store::open`]). Without a configuration nothing happens. A configuration that
/// cannot be loaded is an error, and the store keeps refusing writes (fail closed). The
/// state of the head is known when `validation-status.json` records it for this
/// configuration; otherwise the first validated write runs a full validation.
pub fn install(store: &Store) -> Result<Option<Arc<ShaclGuard>>> {
    let Some(root) = store.root() else {
        return Ok(None);
    };
    let Some((cfg, hash)) = read_config_hashed(root)? else {
        return Ok(None);
    };
    if cfg.mode == GuardMode::Off {
        store.set_guard_required(false);
        return Ok(None);
    }
    let (shapes, file_shapes) = load_shapes(&cfg, Some(root), &store.snapshot())?;
    let loaded = Loaded::new(shapes);
    let n = loaded.shapes.len();
    let g = Arc::new(ShaclGuard::new(
        cfg,
        loaded,
        file_shapes,
        Some((root.to_path_buf(), hash.clone())),
    ));
    let head = store.head_commit().seq;
    // what a crash left of a record that was turned off
    sparkles_core::guard::quality::remove_unused(Some(root), g.recorded());
    g.attach_quality(None, Some(root), head);
    if let Some(b) = StatusFile::read(root, head, &hash) {
        g.inner.set_exact(Some(Exact {
            commit: head,
            counts: b.by_severity,
            per_shape: FxHashMap::default(),
            focus: Arc::new(vec![None; n]),
        }));
        g.inner.set_baseline(Some(b));
    }
    store.set_guard(Some(g.clone()));
    store.set_guard_required(true);
    Ok(Some(g))
}

/// The outcome of [`set_config`].
pub enum SetOutcome {
    /// installed; the validation of the current state
    Installed(Arc<ShaclGuard>, ValidationSummary),
    /// `reject` was refused: the current state has blocking results
    NotConforming(ValidationSummary),
    /// validation is off
    Removed,
}

/// Set (or with `None` / mode `off`, remove) the write-time validation of a store.
/// Runs under the writer lock: the current state is validated with the new
/// configuration, and `reject` is refused when it does not pass (unless the baseline
/// policy is `grandfather`), so no write can commit between the check and the switch.
pub fn set_config(store: &Store, cfg: Option<ValidationConfig>) -> Result<SetOutcome> {
    set_config_with(store, cfg, |_| {})
}

/// [`set_config`] that hands the guard to `installed` while it is published. An error after
/// that says that the configuration may not survive a crash, and the guard stays in force.
#[doc(hidden)]
pub fn set_config_with(
    store: &Store,
    cfg: Option<ValidationConfig>,
    installed: impl FnOnce(&Arc<ShaclGuard>),
) -> Result<SetOutcome> {
    let root = store.root().map(Path::to_path_buf);
    let Some(cfg) = cfg.filter(|c| c.mode != GuardMode::Off) else {
        let _txn = store.write_as(CommitKind::Transaction);
        generic::remove_guard_config(store, root.as_deref())?;
        return Ok(SetOutcome::Removed);
    };
    let txn = store.guard_config_writer()?;
    let view = Arc::new(txn.view());
    let head = view.commit;
    let (mut guard, summary) = prepare(cfg, root.as_deref(), &view, true)?;
    if guard.rejects_initial(&summary) {
        return Ok(SetOutcome::NotConforming(summary));
    }
    let previous = store.guard();
    let recorded = guard.recorded();
    // a record that is turned on again starts anew, or the configuration is refused
    sparkles_core::guard::quality::clear_unused(root.as_deref(), previous.as_deref(), recorded)?;
    let mut written = None;
    if let Some(r) = &root {
        let cfg = &mut guard.inner.engine_mut().cfg;
        if let Some(text) = cfg.shapes.inline.take() {
            // the shapes file is Turtle, whatever the syntax given
            let syntax = inline_syntax(cfg)?;
            let text = if syntax == ShapesSyntax::default() {
                text
            } else {
                crate::syntax::convert(&text, syntax, ShapesSyntax::default(), None)?
            };
            write_atomic(&r.join(SHAPES_FILE), text.as_bytes())?;
            cfg.shapes.file = Some(SHAPES_FILE.into());
            cfg.shapes.sha256 = Some(sha256_hex(text.as_bytes()));
            cfg.shapes.format = None;
        }
        let mut files = vec![CONFIG_FILE];
        if cfg.shapes.file.is_some() {
            files.push(SHAPES_FILE);
        }
        let bytes = serde_json::to_vec_pretty(cfg)?;
        let hash = sha256_hex(&bytes);
        let status = StatusFile::of(&generic::baseline_of(&summary, head), &hash);
        guard.inner.set_persist(Some((r.clone(), hash)));
        written = Some((r, bytes, files, status));
    }
    let guard = Arc::new(guard);
    let publish = || {
        // the record of another language ends with its configuration, and so does that of
        // one that turns the record off
        sparkles_core::guard::quality::retire_unused(previous.as_deref(), recorded);
        guard.attach_quality(previous.as_deref(), root.as_deref(), head);
        store.set_guard(Some(guard.clone()));
        store.set_guard_required(true);
        installed(&guard);
    };
    match written {
        Some((r, bytes, files, status)) => {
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
    cfg: ValidationConfig,
    snap: &Arc<Snapshot>,
    establish: bool,
) -> Result<(Arc<ShaclGuard>, ValidationSummary)> {
    anyhow::ensure!(
        cfg.shapes.file.is_none(),
        "shapes: give the file source inline"
    );
    let (guard, summary) = prepare(cfg, None, snap, establish)?;
    Ok((Arc::new(guard), summary))
}

fn prepare(
    mut cfg: ValidationConfig,
    root: Option<&Path>,
    snap: &Arc<Snapshot>,
    establish: bool,
) -> Result<(ShaclGuard, ValidationSummary)> {
    cfg.check()?;
    let (shapes, file_shapes) = load_shapes(&cfg, root, snap)?;
    let loaded = Loaded::new(shapes);
    cfg.format = 2;
    cfg.language = Some(GuardLanguage::Shacl);
    if establish {
        cfg.updated = Some(sparkles_core::guard::config::now_rfc3339());
    }
    let guard = ShaclGuard::new(cfg, loaded.clone(), file_shapes, None);
    let summary = if establish {
        let checked = guard.inner.engine().full(
            snap,
            &loaded,
            Before::Establish,
            &WriteOptions::default(),
            None,
            snap.commit,
            None,
            |ms| guard.inner.record_full_millis(ms),
        )?;
        let summary = checked.summary;
        if let Some(q) = checked.quality {
            guard
                .inner
                .establish_quality(snap.commit, q.after, Totals::of(&summary));
        }
        guard
            .inner
            .set_baseline(Some(generic::baseline_of(&summary, snap.commit)));
        guard.inner.set_exact(Some(checked.exact));
        summary
    } else {
        ValidationSummary::empty(
            GuardStatus::Skipped,
            guard.config().mode,
            guard.config().threshold,
        )
    };
    Ok((guard, summary))
}

/// The shapes and the configuration a guard validates with at one moment. States that are
/// validated with the same one can be compared, whatever the guard reads later.
#[doc(hidden)]
#[derive(Clone)]
pub struct QualityModel {
    config: String,
    loaded: Loaded,
}

impl QualityModel {
    pub fn config(&self) -> &str {
        &self.config
    }

    /// Whether the two are of one configuration and one reading of its shapes.
    pub fn same(&self, other: &QualityModel) -> bool {
        self.config == other.config && Arc::ptr_eq(&self.loaded.shapes, &other.loaded.shapes)
    }
}

impl ShaclGuard {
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
            .and_then(|g| g.quality(GuardLanguage::Shacl))
            .unwrap_or_else(|| {
                Arc::new(QualityLog::open(GuardLanguage::Shacl, root, head, &config))
            });
        self.inner.attach_quality(log, &config);
    }

    /// The languages whose quality record this guard keeps.
    #[doc(hidden)]
    pub fn recorded(&self) -> &'static [GuardLanguage] {
        if self.config().record {
            &[GuardLanguage::Shacl]
        } else {
            &[]
        }
    }

    /// Identifies what the results depend on: the configuration without its time stamp,
    /// its mode and its reporting.
    fn quality_config(&self) -> String {
        let c = self.config();
        let text = c.shapes.inline.as_ref().map(|t| sha256_hex(t.as_bytes()));
        sha256_hex(
            serde_json::json!([
                c.shapes.graphs,
                text.as_ref().or(c.shapes.sha256.as_ref()),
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
            loaded: self.inner.model(),
        }
    }

    /// The results of `snap` for the quality record under the shapes of `model`, for the
    /// nodes `focus` names or for every target.
    pub fn quality_results(
        &self,
        model: &QualityModel,
        snap: &Arc<Snapshot>,
        focus: Option<&[Term]>,
        o: &WriteOptions,
    ) -> sparkles_core::Result<(Listed, Totals)> {
        let loaded = &model.loaded;
        let shapes = &loaded.shapes;
        let engine = self.inner.engine();
        let deadline = engine.deadline(Instant::now(), o);
        let mut state = engine.state(snap, shapes, o)?;
        let sel = match (focus, &mut state) {
            (Some(nodes), Some(st)) => crate::validate::select_nodes(&mut st.data, shapes, nodes),
            _ => vec![Sel::All; shapes.len()],
        };
        let runs = ShaclEngine::run(state.as_mut(), loaded, &sel, None, deadline)?;
        let mut counts = SeverityCounts::default();
        let mut out = Collector::default();
        for (si, r) in runs.iter().enumerate() {
            add(&mut counts, &counts_of(&r.results));
            collect_quality(&mut out, shapes, si, &r.results, true);
        }
        let conforms = counts == SeverityCounts::default();
        Ok((out.finish(), Totals::new(conforms, counts, false)))
    }

    /// Promote a detached guard under the drained store writer, after its standalone
    /// configuration has been published. Keep the old guard readable as part of the pair.
    #[doc(hidden)]
    pub fn retain_persistent(
        &self,
        cfg: ValidationConfig,
        root: &Path,
        hash: String,
        head: u64,
    ) -> (Arc<Self>, Option<StatusFile>) {
        let eng = self.inner.engine();
        let engine = ShaclEngine {
            cfg,
            tuning: RwLock::new(*eng.tuning.read()),
            file_shapes: eng.file_shapes.clone(),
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
mod control_tests {
    use super::*;
    use sparkles_core::io::RdfFormat;
    use sparkles_core::store::StoreOptions;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn dependency_fix_cancel_during_guard_mapping() {
        let text = (0..128)
            .map(|i| format!("<urn:s{i}> <http://www.w3.org/ns/shacl#targetNode> <urn:x{i}> .\n"))
            .collect::<String>();
        let shapes = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
        let cfg =
            serde_json::from_value(serde_json::json!({"mode":"warn", "shapes":{"inline":text}}))
                .unwrap();
        let guard = ShaclGuard::new(cfg, Loaded::new(shapes.clone()), None, None);
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let engine = guard.inner.engine();
        let post = engine
            .state(&snap, &shapes, &WriteOptions::default())
            .unwrap()
            .unwrap();
        for prior in [None, Some(&post)] {
            let flag = Arc::new(AtomicBool::new(false));
            let opts = WriteOptions {
                cancel: Some(flag.clone()),
                ..Default::default()
            };
            crate::data::observe_mapping_with(Some(flag));
            let result = engine.state_reusing(&snap, &shapes, &opts, prior);
            let mapped = crate::data::mapped_terms();
            crate::data::observe_mapping_with(None);
            assert!(
                matches!(result, Err(sparkles_core::Error::Cancelled)),
                "mapped {mapped}"
            );
            assert!((5..=32).contains(&mapped));
        }
    }

    #[test]
    fn operation_controls_survive_guard_adapter_and_runtime() {
        let text = "@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> a sh:NodeShape ; sh:targetNode <urn:focus> ; sh:nodeKind sh:IRI .";
        let shapes = Shapes::parse(text, RdfFormat::Turtle, None).unwrap();
        let cfg =
            serde_json::from_value(serde_json::json!({"mode":"warn", "shapes":{"inline":text}}))
                .unwrap();
        let guard = ShaclGuard::new(cfg, Loaded::new(shapes.clone()), None, None);
        let store = Store::in_memory(StoreOptions::default());
        let snap = store.snapshot();
        let flag = Arc::new(AtomicBool::new(false));
        let primary = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + Duration::from_secs(30);
        let opts = WriteOptions {
            deadline: Some(deadline),
            cancel: Some(primary.clone()),
            cancellation: Some(sparkles_core::task::Cancellation::from_flags(
                [flag.clone()],
            )),
            ..Default::default()
        };
        let loaded = Loaded::new(shapes.clone());
        for source in 0..3 {
            flag.store(false, Ordering::Relaxed);
            primary.store(false, Ordering::Relaxed);
            let mut opts = opts.clone();
            let mut state = guard
                .inner
                .engine()
                .state(&snap, &shapes, &opts)
                .unwrap()
                .unwrap();
            if source == 2 {
                opts.deadline = Some(Instant::now());
                assert!(matches!(
                    guard.inner.engine().state(&snap, &shapes, &opts),
                    Err(sparkles_core::Error::Timeout)
                ));
                state.opts.deadline = opts.deadline;
            }
            assert_eq!(state.opts.deadline, opts.deadline);
            assert!(state.opts.cancellation.as_ref().unwrap().check().is_ok());
            if source == 0 {
                flag.store(true, Ordering::Relaxed);
            }
            if source == 1 {
                primary.store(true, Ordering::Relaxed);
            }
            let result = ShaclEngine::run(Some(&mut state), &loaded, &[Sel::All], None, deadline);
            assert_eq!(
                state.opts.deadline, opts.deadline,
                "no renewed guard deadline"
            );
            assert!(state.opts.timeout.is_none());
            assert!(if source == 2 {
                matches!(result, Err(sparkles_core::Error::Timeout))
            } else {
                matches!(result, Err(sparkles_core::Error::Cancelled))
            });
        }
    }
}

#[cfg(test)]
#[path = "guard_pending_tests.rs"]
mod pending_tests;
