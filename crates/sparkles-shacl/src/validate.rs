//! The validation engine (SHACL §3–4).

use crate::data::DataGraph;
use crate::memo::{CachedConform, ConformsMemo, ShapeStratification};
use crate::nodeeval::Scope;
use crate::path::{
    CPath, PathArena, PathCache, PathValues, PropertyPath, SubPathId, eval_subpath_checked,
};
use crate::report::{ValidationReport, ValidationResult};
use crate::shapes::{Candidates, Constraint, Qualified, ShapeId, Shapes, Target};
use anyhow::{Result, bail};
use oxrdf::{Literal, NamedNode, Term};
use rustc_hash::FxHashSet;
use sparkles_core::id::Id;
use sparkles_core::sparql::value;
use sparkles_core::store::Snapshot;
use sparkles_core::store::tier::validation_chunks;
use sparkles_core::xsd;
use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

/// Validation options.
#[derive(Clone, Debug)]
pub struct ValidateOptions {
    /// The data graph: `None` = the store's default graph (the union of all graphs if
    /// the store uses a union default graph); a named graph IRI; `urn:x-arq:DefaultGraph`
    /// for the default graph or `urn:x-arq:UnionGraph` for the union of all graphs.
    pub data_graph: Option<String>,
    /// Further graphs merged into the data graph (e.g. the reasoner's
    /// `urn:x-sparkles:inferred`). Graphs that do not exist are ignored.
    pub extra_graphs: Vec<String>,
    /// Graphs never part of the data graph, even when it is the union of all graphs
    /// (e.g. the shapes graphs of write-time validation).
    pub exclude_graphs: Vec<String>,
    /// Validate focus nodes in parallel (rayon).
    pub parallel: bool,
    /// The thread pool parallel validation runs in (the global rayon pool if `None`),
    /// to bound the threads one caller's validations may use.
    pub pool: Option<Arc<rayon::ThreadPool>>,
    pub timeout: Option<Duration>,
    /// Absolute bound shared with an enclosing operation, without phase renewal.
    pub deadline: Option<Instant>,
    /// Cancellation sources for this validation.
    pub cancellation: Option<sparkles_core::task::Cancellation>,
    /// Legacy single-flag cancellation source; prefer [`ValidateOptions::cancellation`].
    pub cancel: Option<Arc<AtomicBool>>,
    /// Stop with [`TooManyResults`] once the report would hold more results than this.
    pub max_results: Option<usize>,
    /// The most units of work one node expression evaluation may take. Each evaluation of a
    /// sub-expression is one unit, and so is each node that a concatenation or a mapping
    /// appends. The nodes that a read of the data returns are not counted, so a large
    /// result is fine. A shared sub-expression counts each time it is evaluated, so a
    /// doubling expression graph stops here and not after exhausting memory. At the
    /// default the ids a concatenation appends take 128 MiB, which is a floor, because
    /// the output and the appended vector are both live and each worker thread of a
    /// parallel validation can hold one.
    pub max_expr_work: u64,
    /// The memory budget of each SPARQL query that a constraint, a node expression or a
    /// rule runs, in bytes. `None` keeps the query engine's default.
    pub query_memory: Option<u64>,
    /// Admission shared by queries embedded in an enclosing rules run.
    pub query_memory_parent: Option<sparkles_budget::ParentHandle>,
    /// The graphs that queries embedded in the shapes may read, `GRAPH` included (`None`:
    /// every graph). The policy must be bound to the validated snapshot, which already
    /// leaves out the triples it hides. It does not narrow the data graph itself, which
    /// [`exclude_graphs`](Self::exclude_graphs) does.
    pub graphs: Option<Arc<sparkles_core::access::GraphAccess>>,
}

/// The default of [`ValidateOptions::max_expr_work`].
pub const DEFAULT_MAX_EXPR_WORK: u64 = 1 << 24;

/// A report that would hold more than [`ValidateOptions::max_results`] results.
#[derive(Debug)]
pub struct TooManyResults {
    pub limit: usize,
}

impl std::fmt::Display for TooManyResults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the validation report exceeds {} results", self.limit)
    }
}

impl std::error::Error for TooManyResults {}

impl Default for ValidateOptions {
    fn default() -> Self {
        ValidateOptions {
            data_graph: None,
            extra_graphs: Vec::new(),
            exclude_graphs: Vec::new(),
            parallel: true,
            pool: None,
            timeout: None,
            deadline: None,
            cancellation: None,
            cancel: None,
            max_results: None,
            max_expr_work: DEFAULT_MAX_EXPR_WORK,
            query_memory: None,
            query_memory_parent: None,
            graphs: None,
        }
    }
}

pub(crate) fn normalize_deadline(
    deadline: Option<Instant>,
    timeout: Option<Duration>,
    now: Instant,
) -> Option<Instant> {
    let relative = timeout.and_then(|timeout| now.checked_add(timeout));
    deadline.into_iter().chain(relative).min()
}

pub(crate) fn merge_cancellation(
    cancel: Option<&Arc<AtomicBool>>,
    cancellation: Option<&sparkles_core::task::Cancellation>,
) -> Option<sparkles_core::task::Cancellation> {
    let flag = cancel.map(|c| sparkles_core::task::Cancellation::from_flags([Arc::clone(c)]));
    match (flag, cancellation) {
        (Some(a), Some(b)) => Some(a.combine(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b.clone()),
        (None, None) => None,
    }
}

pub(crate) struct ValidationControls {
    pub deadline: Option<Instant>,
    pub cancellation: Option<sparkles_core::task::Cancellation>,
    /// the shared work allowance of a form check's target discovery
    pub meter: Option<Meter>,
}

/// A work allowance that an engine shares with the discovery that runs it. Every row a
/// data read visits, every node an expression produces and every row an embedded query
/// produces counts against it, so an evaluation stops before it can outgrow the allowance.
#[derive(Clone)]
pub(crate) struct Meter {
    pub used: Arc<AtomicU64>,
    pub limit: u64,
}

impl Meter {
    fn spend(&self, units: u64) -> sparkles_core::Result<()> {
        let requested = self
            .used
            .fetch_add(units, AtomicOrdering::Relaxed)
            .saturating_add(units);
        if requested > self.limit {
            return Err(sparkles_core::Error::BudgetExceeded(
                sparkles_core::Budget {
                    kind: sparkles_core::BudgetKind::ValidationWork,
                    limit: self.limit,
                    requested,
                },
            ));
        }
        Ok(())
    }
}

impl ValidationControls {
    fn new(opts: &ValidateOptions) -> Self {
        Self {
            deadline: normalize_deadline(opts.deadline, opts.timeout, Instant::now()),
            cancellation: merge_cancellation(opts.cancel.as_ref(), opts.cancellation.as_ref()),
            meter: None,
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.deadline.is_some() || self.cancellation.is_some() || self.meter.is_some()
    }

    /// Count `units` of work that no data read has counted.
    pub(crate) fn spend(&self, units: u64) -> sparkles_core::Result<()> {
        match &self.meter {
            Some(meter) => meter.spend(units),
            None => Ok(()),
        }
    }

    fn check(&self) -> sparkles_core::Result<()> {
        self.spend(1)?;
        if let Some(cancellation) = &self.cancellation {
            cancellation.check()?;
        }
        crate::data::check_deadline(self.deadline)
    }
}

/// Validate the data graph of a snapshot against a shapes graph.
pub fn validate(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    opts: &ValidateOptions,
) -> Result<ValidationReport> {
    validate_impl(snap, shapes, opts, None, None)
}

/// Validate with bounds on embedded SPARQL and estimated retained report memory.
/// From `query`, use the intermediate rows, bytes, produced rows and shared work
/// counter. The validation deadline and data selection are supplied by `opts`.
pub fn validate_controlled(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    opts: &ValidateOptions,
    query: &sparkles_core::sparql::QueryOptions,
    max_report_bytes: Option<u64>,
) -> Result<ValidationReport> {
    validate_impl(snap, shapes, opts, Some(query), max_report_bytes)
}

fn validate_impl(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    opts: &ValidateOptions,
    query: Option<&sparkles_core::sparql::QueryOptions>,
    max_report_bytes: Option<u64>,
) -> Result<ValidationReport> {
    let controls = ValidationControls::new(opts);
    let (data, ids) = DataGraph::new_checked(
        snap.clone(),
        opts.data_graph.as_deref(),
        &opts.extra_graphs,
        &opts.exclude_graphs,
        shapes,
        || controls.check(),
    )?;
    let mut engine = Engine::new_checked(shapes, &data, ids, opts, controls, None)?;
    engine.query_limits = query.cloned();
    if let Some(q) = query {
        engine.conforms_memo.tighten_budget(q.max_memory_bytes);
        engine.path_cache.tighten_budget(q.max_memory_bytes);
    }
    engine.report_bytes = max_report_bytes.map(sparkles_core::validation::ReportBytes::new);
    engine.check_limits()?;
    engine.run(None)
}

/// Validate a set of nodes, each against the shapes whose targets select it, in one
/// report: [`validate_node`] for many nodes over one data graph. Duplicate nodes are
/// validated once.
pub fn validate_nodes(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    nodes: &[Term],
    opts: &ValidateOptions,
) -> Result<ValidationReport> {
    let (mut data, ids) = DataGraph::new(
        snap.clone(),
        opts.data_graph.as_deref(),
        &opts.extra_graphs,
        &opts.exclude_graphs,
        shapes,
    )?;
    let focus: Vec<Id> = nodes
        .iter()
        .map(|n| resolve_focus(&mut data, n, shapes))
        .collect();
    let engine = Engine::new(shapes, &data, ids, opts)?;
    engine.run_nodes(&focus)
}

/// Validate a single node against the shapes whose targets select it (Jena
/// `ShaclValidator.validate(shapes, graph, node)`).
pub fn validate_node(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    node: &Term,
    opts: &ValidateOptions,
) -> Result<ValidationReport> {
    let (mut data, ids) = DataGraph::new(
        snap.clone(),
        opts.data_graph.as_deref(),
        &opts.extra_graphs,
        &opts.exclude_graphs,
        shapes,
    )?;
    let focus = resolve_focus(&mut data, node, shapes);
    let engine = Engine::new(shapes, &data, ids, opts)?;
    engine.run_nodes(&[focus])
}

/// The shapes whose targets select `node` in the data graph of `opts`, in shape order:
/// the shapes [`validate_node`] would validate the node against. Deactivated shapes are
/// left out.
pub fn shapes_for_node(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    node: &Term,
    opts: &ValidateOptions,
) -> Result<Vec<ShapeId>> {
    let (mut data, ids) = DataGraph::new(
        snap.clone(),
        opts.data_graph.as_deref(),
        &opts.extra_graphs,
        &opts.exclude_graphs,
        shapes,
    )?;
    let focus = resolve_focus(&mut data, node, shapes);
    let engine = Engine::new(shapes, &data, ids, opts)?;
    let mut out = Vec::new();
    for (si, shape) in shapes.shapes.iter().enumerate() {
        if shape.targets.is_empty() || shape.deactivated {
            continue;
        }
        engine.check_limits()?;
        if engine.is_target(si, focus)? {
            out.push(si);
        }
    }
    Ok(out)
}

/// The node shapes that would target a new instance of `class`: those with a class
/// target (explicit or implicit) of `class` or of a class `class` is a subclass of in the
/// data graph. Targets by node, by subject or object of a predicate, by expression and
/// `sh:targetWhere` depend on data a new resource does not have yet, so they do not count.
pub fn shapes_for_class(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    class: &Term,
    opts: &ValidateOptions,
) -> Result<Vec<ShapeId>> {
    let (mut data, ids) = DataGraph::new(
        snap.clone(),
        opts.data_graph.as_deref(),
        &opts.extra_graphs,
        &opts.exclude_graphs,
        shapes,
    )?;
    let cls = data.resolve(class, shapes.bnodes_in_store);
    let engine = Engine::new(shapes, &data, ids, opts)?;
    let mut out = Vec::new();
    for (si, shape) in shapes.shapes.iter().enumerate() {
        if shape.deactivated {
            continue;
        }
        engine.check_limits()?;
        for t in &shape.targets {
            if let Target::Class(c) = t {
                let c = engine.id(*c);
                if c == cls || data.subclasses(c)?.contains(&cls) {
                    out.push(si);
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// The id of a focus node named by a caller: a blank node with the label of a stored one
/// (`b…`) is that stored node, whatever the scope of the shapes' own blank nodes, and any
/// other term resolves as the shapes' terms do.
pub(crate) fn resolve_focus(data: &mut DataGraph, node: &Term, shapes: &Shapes) -> Id {
    if let Term::BlankNode(b) = node
        && let Some(id) = sparkles_core::store::parse_bnode_label(b.as_str())
    {
        return id;
    }
    data.resolve(node, shapes.bnodes_in_store)
}

/// Select `nodes` for every shape: the terms of the data, or labels of its blank nodes.
pub(crate) fn select_nodes(data: &mut DataGraph, shapes: &Shapes, nodes: &[Term]) -> Vec<Sel> {
    let ids: Vec<Id> = nodes
        .iter()
        .map(|n| resolve_focus(data, n, shapes))
        .collect();
    vec![Sel::Nodes(ids); shapes.len()]
}

/// The focus nodes a shape is validated on (see [`validate_selected`]).
#[derive(Clone, Debug)]
pub(crate) enum Sel {
    /// none: the shape is not validated
    Skip,
    /// every focus node of its targets
    All,
    /// those of these nodes that its targets select
    Nodes(Vec<Id>),
    /// Already admitted actual targets; do not enumerate or retest targets.
    Admitted(Vec<Id>),
}

/// The outcome of one shape of [`validate_selected`].
#[derive(Debug, Default)]
pub(crate) struct ShapeRun {
    pub results: Vec<ValidationResult>,
    /// the focus nodes validated
    pub focus: usize,
}

/// Validate each shape (by [`ShapeId`]) on the focus nodes `sel` picks for it, over
/// `data` (with `ids`, the ids of the shapes' terms in it). Ids in `sel` may be ids of
/// `ids_of`, a later state of the same store than `data` (the post-state of a write
/// whose pre-state `data` reads): an id of a term `data` does not have is resolved by
/// its term, so a `sh:targetNode` the write added still matches.
pub(crate) fn validate_selected(
    data: &mut DataGraph,
    ids: &[Id],
    shapes: &Shapes,
    opts: &ValidateOptions,
    sel: &[Sel],
    ids_of: Option<&Snapshot>,
    compilation: Option<&Compilation>,
) -> Result<Vec<ShapeRun>> {
    let mut sel = std::borrow::Cow::Borrowed(sel);
    if let Some(after) = ids_of {
        let known = data.snap.dvocab_len;
        for s in sel.to_mut() {
            if let Sel::Nodes(nodes) | Sel::Admitted(nodes) = s {
                for n in nodes.iter_mut() {
                    // a delta id past the snapshot's vocabulary: a term it does not have
                    let unknown = n.tag() == sparkles_core::id::Tag::Delta && n.payload() >= known;
                    if unknown && let Some(t) = after.term(*n) {
                        *n = data.resolve(&t, shapes.bnodes_in_store);
                    }
                }
            }
        }
    }
    let engine = Engine::new_checked(
        shapes,
        data,
        ids.to_vec(),
        opts,
        ValidationControls::new(opts),
        compilation,
    )?;
    engine.run_shapes(&sel)
}

/// Evaluate only selected guard targets, in schema order. Dependencies
/// can still use the complete shape graph and the ordinary recursion stack.
pub(crate) fn validate_sparse(
    data: &mut DataGraph,
    ids: &[Id],
    shapes: &Shapes,
    opts: &ValidateOptions,
    mut sel: Vec<(ShapeId, Sel)>,
    ids_of: Option<&Snapshot>,
    compilation: &Compilation,
) -> Result<Vec<ShapeRun>> {
    if sel.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(after) = ids_of {
        let known = data.snap.dvocab_len;
        for (_, s) in &mut sel {
            if let Sel::Nodes(nodes) | Sel::Admitted(nodes) = s {
                for id in nodes {
                    if id.tag() == sparkles_core::id::Tag::Delta
                        && id.payload() >= known
                        && let Some(t) = after.term(*id)
                    {
                        *id = data.resolve(&t, shapes.bnodes_in_store);
                    }
                }
            }
        }
    }
    let engine = Engine::new_checked(
        shapes,
        data,
        ids.to_vec(),
        opts,
        ValidationControls::new(opts),
        Some(compilation),
    )?;
    sel.iter().map(|(si, s)| engine.run_shape(*si, s)).collect()
}

/// Result path of a raw result.
pub(crate) enum RPath {
    None,
    /// the path of the source shape
    Shape,
    Pred(Id),
    Path(PropertyPath),
}

/// Result sink: collects results, or (when probing conformance) stops at the first.
pub(crate) struct Out {
    collect: bool,
    pub results: Vec<ValidationResult>,
    pub failed: bool,
}

impl Out {
    pub(crate) fn collect() -> Out {
        Out {
            collect: true,
            results: Vec::new(),
            failed: false,
        }
    }
    fn probe() -> Out {
        Out {
            collect: false,
            results: Vec::new(),
            failed: false,
        }
    }
    #[inline]
    pub fn stop(&self) -> bool {
        !self.collect && self.failed
    }
}

/// Per-thread evaluation state: the (shape, focus) stack for recursive shapes.
#[derive(Default)]
pub(crate) struct Cx {
    stack: Vec<(ShapeId, Id)>,
    /// peak `stack.len()` reached during the current `conforms` evaluation
    peak_stack_len: usize,
    /// nesting of node expression evaluations
    pub depth: usize,
    /// units of work of the top-level evaluation in progress, counted against the budget
    pub expr_work: u64,
    /// nodes that its evaluations produced, which set how often the deadline is checked
    pub expr_seen: u64,
}

impl Cx {
    #[inline]
    pub(crate) fn push_frame(&mut self, si: ShapeId, f: Id) {
        self.stack.push((si, f));
        self.note_peak_depth(self.stack.len());
    }

    #[inline]
    pub(crate) fn pop_frame(&mut self) {
        self.stack.pop();
    }

    #[inline]
    fn note_peak_depth(&mut self, depth: usize) {
        if depth > self.peak_stack_len {
            self.peak_stack_len = depth;
        }
    }
}

/// Owned by one immutable shapes graph. Data caches and recursion
/// state stay local to each engine.
#[derive(Default)]
pub(crate) struct Compilation {
    strat: std::sync::OnceLock<Arc<ShapeStratification>>,
    paths: parking_lot::RwLock<Option<CompiledPaths>>,
}

#[derive(Clone)]
struct CompiledPaths {
    generation: u64,
    paths: Arc<Vec<Option<CPath>>>,
    expr_paths: Arc<Vec<Option<CPath>>>,
    path_arena: Arc<PathArena>,
    shape_subpaths: Arc<Vec<Option<SubPathId>>>,
    has_complex_path: bool,
}

pub(crate) struct Engine<'a> {
    pub shapes: &'a Shapes,
    pub data: &'a DataGraph,
    /// store id of each term of the shapes' term table
    pub ids: Vec<Id>,
    pub(crate) paths: Arc<Vec<Option<CPath>>>,
    /// the compiled path of each `shnex:pathValues` expression
    pub expr_paths: Arc<Vec<Option<CPath>>>,
    /// Canonical inverse-pushed sub-path arena for complex property paths.
    path_arena: Arc<PathArena>,
    /// Lowered sub-path id for each complex shape path (`None` for node or simple predicate shapes).
    shape_subpaths: Arc<Vec<Option<SubPathId>>>,
    /// Query-scoped bounded suffix & closure cache for complex property paths.
    pub(crate) path_cache: PathCache,
    strat: Arc<ShapeStratification>,
    conforms_memo: ConformsMemo,
    pub(crate) parallel: bool,
    pub(crate) pool: Option<Arc<rayon::ThreadPool>>,
    pub controls: ValidationControls,
    pub(crate) max_results: Option<usize>,
    /// the most units of work one node expression evaluation may take
    pub max_expr_work: u64,
    /// the memory budget of each query ([`ValidateOptions::query_memory`])
    pub query_memory: Option<u64>,
    pub query_limits: Option<sparkles_core::sparql::QueryOptions>,
    pub query_memory_parent: Option<sparkles_budget::ParentHandle>,
    /// the graphs embedded queries may read ([`ValidateOptions::graphs`])
    pub graphs: Option<Arc<sparkles_core::access::GraphAccess>>,
    report_bytes: Option<sparkles_core::validation::ReportBytes>,
    /// results collected so far (checked against `max_results`)
    collected: AtomicUsize,
    /// the queries node expressions have run, which keep the new blank nodes of each
    /// apart ([`Engine::result_id`])
    pub(crate) query_calls: std::sync::atomic::AtomicU64,
}

/// Members past which a list counts as ill-formed (a hostile list cannot exhaust memory).
const MAX_LIST_MEMBERS: usize = 1 << 24;

/// A one-element result message.
fn msg(s: String) -> Vec<Literal> {
    vec![Literal::new_simple_literal(s)]
}

impl<'a> Engine<'a> {
    pub(crate) fn new_for_expressions(
        shapes: &'a Shapes,
        data: &'a DataGraph,
        ids: Vec<Id>,
        opts: &ValidateOptions,
    ) -> Result<Engine<'a>> {
        Engine::new(shapes, data, ids, opts)
    }

    pub(crate) fn new(
        shapes: &'a Shapes,
        data: &'a DataGraph,
        ids: Vec<Id>,
        opts: &ValidateOptions,
    ) -> Result<Engine<'a>> {
        Self::new_checked(shapes, data, ids, opts, ValidationControls::new(opts), None)
    }

    fn new_checked(
        shapes: &'a Shapes,
        data: &'a DataGraph,
        ids: Vec<Id>,
        opts: &ValidateOptions,
        controls: ValidationControls,
        compilation: Option<&Compilation>,
    ) -> Result<Engine<'a>> {
        let check = || controls.check();
        check()?;
        let generation = data.snap.generation.uid;
        let cached = compilation.and_then(|c| {
            c.paths
                .read()
                .as_ref()
                .filter(|x| x.generation == generation)
                .cloned()
        });
        let CompiledPaths {
            paths,
            expr_paths,
            path_arena,
            shape_subpaths,
            has_complex_path,
            ..
        } = if let Some(paths) = cached {
            paths
        } else {
            // Only immutable vocabulary IDs survive a rejected candidate.
            let mut stable = true;
            let mut lookup = |n: &NamedNode| {
                let id = data
                    .snap
                    .lookup_iri(n.as_str())
                    .unwrap_or(Id::local(u64::MAX >> 8));
                stable &= id.tag() == sparkles_core::id::Tag::Vocab;
                id
            };
            let mut compile = |path: &PropertyPath| {
                if controls.active() {
                    CPath::compile_checked(path, &mut lookup, &check)
                } else {
                    Ok(CPath::compile(path, &mut lookup))
                }
            };
            let expr_paths = shapes
                .exprs
                .iter()
                .enumerate()
                .map(|(i, e)| {
                    if i % 256 == 0 {
                        check()?;
                    }
                    Ok(match e {
                        crate::nodeexpr::Expr::PathValues { path, .. } => Some(compile(path)?),
                        _ => None,
                    })
                })
                .collect::<sparkles_core::Result<Vec<_>>>()?;
            let paths = shapes
                .shapes
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    if i % 256 == 0 {
                        check()?;
                    }
                    s.path.as_ref().map(&mut compile).transpose()
                })
                .collect::<sparkles_core::Result<Vec<_>>>()?;
            let mut path_arena = PathArena::default();
            let mut has_complex_path = false;
            let mut shape_subpaths = Vec::with_capacity(paths.len());
            for (i, path) in paths.iter().enumerate() {
                if i.is_multiple_of(256) {
                    check()?;
                }
                let sub = match path {
                    Some(p) if crate::sweep::simple_pred(p).is_none() => {
                        has_complex_path = true;
                        Some(path_arena.lower_checked(p, &check)?)
                    }
                    _ => None,
                };
                shape_subpaths.push(sub);
            }
            let compiled = CompiledPaths {
                generation,
                paths: Arc::new(paths),
                expr_paths: Arc::new(expr_paths),
                path_arena: Arc::new(path_arena),
                shape_subpaths: Arc::new(shape_subpaths),
                has_complex_path,
            };
            if stable && let Some(c) = compilation {
                *c.paths.write() = Some(compiled.clone());
            }
            compiled
        };
        let strat = if let Some(s) = compilation.and_then(|c| c.strat.get()) {
            s.clone()
        } else {
            let strat = Arc::new(ShapeStratification::build(shapes, &check)?);
            if let Some(c) = compilation {
                let _ = c.strat.set(strat.clone());
            }
            strat
        };
        let conforms_memo = ConformsMemo::new(opts.query_memory);
        let path_cache = PathCache::new(
            opts.query_memory,
            opts.query_memory_parent.clone(),
            has_complex_path,
        );
        check()?;
        Ok(Engine {
            shapes,
            data,
            ids,
            paths,
            expr_paths,
            path_arena,
            shape_subpaths,
            path_cache,
            strat,
            conforms_memo,
            parallel: opts.parallel,
            pool: opts.pool.clone(),
            controls,
            max_results: opts.max_results,
            max_expr_work: opts.max_expr_work,
            query_memory: opts.query_memory,
            query_limits: None,
            query_memory_parent: opts.query_memory_parent.clone(),
            graphs: opts.graphs.clone(),
            report_bytes: None,
            collected: AtomicUsize::new(0),
            query_calls: Default::default(),
        })
    }

    /// Count every read and evaluation of this engine against `meter`, the work that its
    /// embedded queries do and the memory they hold included.
    pub(crate) fn metered(&mut self, meter: Meter) {
        let memory = meter.limit.saturating_mul(128);
        self.max_expr_work = self.max_expr_work.min(meter.limit);
        self.query_memory = Some(self.query_memory.map_or(memory, |m| m.min(memory)));
        self.query_limits = Some(sparkles_core::sparql::QueryOptions {
            max_rows_produced: Some(meter.limit),
            work: Some(meter.used.clone()),
            ..self.query_limits.take().unwrap_or_default()
        });
        self.controls.meter = Some(meter);
    }

    pub(crate) fn check_limits(&self) -> Result<()> {
        self.check_data_scan().map_err(Into::into)
    }

    pub(crate) fn check_data_scan(&self) -> sparkles_core::Result<()> {
        self.controls.check()
    }

    /// Whether a result-count or report-byte cap is active (which requires exact scalar
    /// focus and constraint evaluation order to preserve error precedence).
    pub(crate) fn has_result_cap(&self) -> bool {
        self.max_results.is_some() || self.report_bytes.is_some()
    }

    /// Admit a report entry or a nested detail before retaining it.
    fn admit_result(&self, result: &ValidationResult) -> Result<()> {
        if let Some(bytes) = &self.report_bytes {
            bytes.admit(result.retained_bytes())?;
        }
        let Some(limit) = self.max_results else {
            return Ok(());
        };
        self.collected
            .try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |n| {
                (n < limit).then(|| n + 1)
            })
            .map_err(|_| TooManyResults { limit })?;
        Ok(())
    }

    #[inline]
    pub fn id(&self, t: crate::shapes::Tid) -> Id {
        self.ids[t as usize]
    }

    pub fn term(&self, id: Id) -> Result<Term> {
        match self.data.term(id) {
            Some(t) => Ok(t),
            None => bail!("cannot decode id {id:?}"),
        }
    }

    pub(crate) fn value(&self, id: Id) -> Result<value::Value> {
        self.data
            .value(id)
            .ok_or_else(|| anyhow::anyhow!("cannot decode id {id:?}"))
    }

    #[cfg(test)]
    pub(crate) fn run_all_for_test(&self) -> Result<ValidationReport> {
        self.run(None)
    }

    #[cfg(test)]
    pub(crate) fn memo_hits(&self) -> usize {
        self.conforms_memo.hits()
    }

    #[cfg(test)]
    pub(crate) fn path_cache_hits(&self) -> usize {
        self.path_cache.hits()
    }

    #[cfg(test)]
    pub(crate) fn path_cache_bytes(&self) -> usize {
        self.path_cache.allocated_bytes_upper_bound()
    }

    fn run(&self, only: Option<Id>) -> Result<ValidationReport> {
        match only {
            Some(f) => self.run_nodes(&[f]),
            None => self.run_sel(&vec![Sel::All; self.shapes.shapes.len()]),
        }
    }

    /// Validate `nodes` against the shapes whose targets select them.
    fn run_nodes(&self, nodes: &[Id]) -> Result<ValidationReport> {
        self.run_sel(&vec![Sel::Nodes(nodes.to_vec()); self.shapes.shapes.len()])
    }

    fn run_sel(&self, sel: &[Sel]) -> Result<ValidationReport> {
        let results: Vec<ValidationResult> = self
            .run_shapes(sel)?
            .into_iter()
            .flat_map(|r| r.results)
            .collect();
        Ok(ValidationReport {
            conforms: results.is_empty(),
            results,
        })
    }

    /// Validate each shape with targets on the focus nodes `sel` picks for it, in shape
    /// order: the results and the number of focus nodes of every shape.
    fn run_shapes(&self, sel: &[Sel]) -> Result<Vec<ShapeRun>> {
        sel.iter()
            .enumerate()
            .map(|(si, s)| self.run_shape(si, s))
            .collect()
    }

    fn run_shape(&self, si: ShapeId, sel: &Sel) -> Result<ShapeRun> {
        let shape = &self.shapes.shapes[si];
        let mut run = ShapeRun::default();
        if shape.targets.is_empty() || shape.deactivated {
            return Ok(run);
        }
        self.check_limits()?;
        let focus = match sel {
            Sel::Skip => {
                return Ok(run);
            }
            Sel::All => self.focus_nodes(si)?,
            Sel::Admitted(nodes) => nodes.clone(),
            Sel::Nodes(nodes) => {
                let mut seen = FxHashSet::default();
                let mut out = Vec::new();
                for &f in nodes {
                    if seen.insert(f) && self.is_target(si, f)? {
                        out.push(f);
                    }
                }
                out
            }
        };
        run.focus = focus.len();
        if !self.has_result_cap()
            && (focus.len() >= crate::sweep::SWEEP_MIN_FOCUS
                || (focus.len() >= 2 && self.shape_has_batchable_sparql(si)?))
        {
            let mut sorted_focus = focus;
            sorted_focus.sort_unstable();
            sorted_focus.dedup();
            self.validate_shape_batch(si, &sorted_focus, &[], &mut run.results)?;
            self.check_limits()?;
        } else {
            run.results = self.run_focus_slice(si, &focus, None, &[])?;
        }
        Ok(run)
    }

    fn run_focus_slice(
        &self,
        si: ShapeId,
        focus: &[Id],
        only_constraints: Option<&[usize]>,
        stack_frames: &[ShapeId],
    ) -> Result<Vec<ValidationResult>> {
        let chunk = |nodes: &[Id]| -> Result<Vec<ValidationResult>> {
            let mut out = Out::collect();
            let mut cx = Cx::default();
            for (i, &f) in nodes.iter().enumerate() {
                if i % 256 == 0 {
                    self.check_limits()?;
                }
                for &frame in stack_frames {
                    cx.push_frame(frame, f);
                }
                let r = match only_constraints {
                    None => self.validate_focus(si, f, &mut out, &mut cx),
                    Some(indices) => self.validate_focus_subset(si, f, indices, &mut out, &mut cx),
                };
                for _ in 0..stack_frames.len() {
                    cx.pop_frame();
                }
                r?;
            }
            Ok(out.results)
        };
        if self.parallel && focus.len() >= 512 {
            let parts = validation_chunks(self.pool.as_deref(), focus, 256, chunk);
            let mut results = Vec::new();
            for p in parts {
                results.extend(p?);
            }
            Ok(results)
        } else {
            chunk(focus)
        }
    }

    fn validate_focus_subset(
        &self,
        si: ShapeId,
        focus: Id,
        indices: &[usize],
        out: &mut Out,
        cx: &mut Cx,
    ) -> Result<()> {
        let shape = &self.shapes.shapes[si];
        if self.deactivated_at(si, focus, cx)? {
            return Ok(());
        }
        let values =
            if shape.path.is_some() && (shape.values.is_some() || shape.default_value.is_some()) {
                let base = self.value_nodes(si, focus)?;
                PathValues::Owned(self.extend_values(si, focus, base, cx)?)
            } else {
                self.value_nodes_cached(si, focus)?
            };
        for &idx in indices {
            self.check(
                si,
                &shape.constraints[idx],
                focus,
                values.as_slice(),
                out,
                cx,
            )?;
            if out.stop() {
                break;
            }
        }
        Ok(())
    }

    fn shape_has_batchable_sparql(&self, si: ShapeId) -> Result<bool> {
        let mut visited = FxHashSet::default();
        let mut stack: Vec<(ShapeId, usize)> = Vec::new();
        let mut steps = 0usize;

        let try_push =
            |s: ShapeId, visited: &mut FxHashSet<ShapeId>, stack: &mut Vec<(ShapeId, usize)>| {
                if !visited.insert(s) {
                    return;
                }
                let shape = &self.shapes.shapes[s];
                if shape.deactivated
                    || shape.deactivated_expr.is_some()
                    || (shape.path.is_some()
                        && (shape.values.is_some() || shape.default_value.is_some()))
                {
                    return;
                }
                stack.push((s, 0));
            };

        try_push(si, &mut visited, &mut stack);
        while let Some((cur, next_idx)) = stack.last_mut() {
            if steps.is_multiple_of(256) {
                #[cfg(test)]
                control_tests::observe_discovery_poll(steps);
                self.check_limits()?;
            }
            steps += 1;

            let cur = *cur;
            let shape = &self.shapes.shapes[cur];
            if *next_idx >= shape.constraints.len() {
                stack.pop();
                continue;
            }
            let c = &shape.constraints[*next_idx];
            *next_idx += 1;
            match c {
                Constraint::Sparql(_) | Constraint::Component(_) => return Ok(true),
                Constraint::Property(ps) if shape.path.is_none() => {
                    try_push(*ps, &mut visited, &mut stack);
                }
                _ => {}
            }
        }
        Ok(false)
    }

    fn validate_shape_batch(
        &self,
        si: ShapeId,
        sorted_focus: &[Id],
        stack_frames: &[ShapeId],
        results: &mut Vec<ValidationResult>,
    ) -> Result<()> {
        let shape = &self.shapes.shapes[si];
        if shape.deactivated
            || shape.deactivated_expr.is_some()
            || (shape.path.is_some() && (shape.values.is_some() || shape.default_value.is_some()))
        {
            results.extend(self.run_focus_slice(si, sorted_focus, None, stack_frames)?);
            return Ok(());
        }
        let sweep_eligible = sorted_focus.len() >= crate::sweep::SWEEP_MIN_FOCUS;
        let simple_prop = self.paths[si].as_ref().and_then(crate::sweep::simple_pred);
        let mut remaining: Vec<usize> = Vec::new();
        for (idx, c) in shape.constraints.iter().enumerate() {
            self.check_limits()?;
            match c {
                Constraint::Sparql(sc) => {
                    let mut out = Out::collect();
                    if self.check_sparql_batch(si, sc, sorted_focus, &mut out)? {
                        results.extend(out.results);
                    } else {
                        remaining.push(idx);
                    }
                }
                Constraint::Component(cc) if !cc.ask => {
                    let mut out = Out::collect();
                    if self.check_component_select_batch(si, cc, sorted_focus, &mut out)? {
                        results.extend(out.results);
                    } else {
                        remaining.push(idx);
                    }
                }
                Constraint::Component(cc) if cc.ask && sorted_focus.len() >= 2 => {
                    if let Some(mut session) = self.begin_ask_batch(si, cc)? {
                        let mut out = Out::collect();
                        let mut buf: Vec<(Id, Id)> = Vec::with_capacity(
                            session.chunk_size.min(sorted_focus.len().saturating_mul(2)),
                        );
                        if shape.path.is_none() {
                            for (i, &f) in sorted_focus.iter().enumerate() {
                                if i.is_multiple_of(256) {
                                    self.check_limits()?;
                                }
                                buf.push((f, f));
                                if buf.len() >= session.chunk_size {
                                    session.run_chunk(self, &buf, &mut out)?;
                                    buf.clear();
                                }
                            }
                        } else if let Some((pred, inverse)) = simple_prop
                            && sweep_eligible
                        {
                            let chunk_cap = session.chunk_size;
                            self.sweep_simple_property_pairs(
                                pred,
                                inverse,
                                sorted_focus,
                                |f, v| {
                                    buf.push((f, v));
                                    if buf.len() >= chunk_cap {
                                        session.run_chunk(self, &buf, &mut out)?;
                                        buf.clear();
                                    }
                                    Ok(())
                                },
                            )?;
                        } else {
                            for (i, &f) in sorted_focus.iter().enumerate() {
                                if i.is_multiple_of(256) {
                                    self.check_limits()?;
                                }
                                let values = self.value_nodes_cached(si, f)?;
                                for &v in values.as_slice() {
                                    buf.push((f, v));
                                    if buf.len() >= session.chunk_size {
                                        session.run_chunk(self, &buf, &mut out)?;
                                        buf.clear();
                                    }
                                }
                            }
                        }
                        if !buf.is_empty() {
                            session.run_chunk(self, &buf, &mut out)?;
                        }
                        results.extend(out.results);
                    } else {
                        remaining.push(idx);
                    }
                }
                Constraint::Property(ps) if shape.path.is_none() => {
                    if stack_frames.contains(ps) {
                        // In scalar mode, `Constraint::Property(*ps)` on a node shape
                        // (`values == &[focus]`) skips `(*ps, focus)` when already on
                        // `cx.stack`.
                        continue;
                    }
                    let child = &self.shapes.shapes[*ps];
                    let child_has_computed_values = child.path.is_some()
                        && (child.values.is_some() || child.default_value.is_some());
                    if stack_frames.len() < 64
                        && !child.deactivated
                        && child.deactivated_expr.is_none()
                        && !child_has_computed_values
                        && (sweep_eligible || self.shape_has_batchable_sparql(*ps)?)
                    {
                        let mut next_frames = Vec::with_capacity(stack_frames.len() + 1);
                        next_frames.extend_from_slice(stack_frames);
                        next_frames.push(*ps);
                        self.validate_shape_batch(*ps, sorted_focus, &next_frames, results)?;
                    } else {
                        remaining.push(idx);
                    }
                }
                _ => remaining.push(idx),
            }
        }
        if !remaining.is_empty() {
            if sweep_eligible {
                if let Some((pred, inverse)) = simple_prop {
                    let prepared = self.prepare_constraints(si, &remaining, sorted_focus.len())?;
                    self.sweep_simple_property(
                        si,
                        pred,
                        inverse,
                        sorted_focus,
                        &prepared,
                        stack_frames,
                        results,
                    )?;
                } else if shape.path.is_none() {
                    let prepared = self.prepare_constraints(si, &remaining, sorted_focus.len())?;
                    self.sweep_node_constraints(
                        si,
                        sorted_focus,
                        &prepared,
                        stack_frames,
                        results,
                    )?;
                } else {
                    let prepared = self.prepare_constraints(si, &remaining, sorted_focus.len())?;
                    self.sweep_complex_property(
                        si,
                        sorted_focus,
                        &prepared,
                        stack_frames,
                        results,
                    )?;
                }
            } else {
                results.extend(self.run_focus_slice(
                    si,
                    sorted_focus,
                    Some(&remaining),
                    stack_frames,
                )?);
            }
        }
        Ok(())
    }

    /// Focus nodes of a shape's targets (distinct, in target order).
    pub(crate) fn focus_nodes(&self, si: ShapeId) -> Result<Vec<Id>> {
        let mut out = Vec::new();
        let mut seen = FxHashSet::default();
        let check = || self.check_data_scan();
        for t in &self.shapes.shapes[si].targets {
            self.check_limits()?;
            let nodes = match *t {
                Target::Node(t) => vec![self.id(t)],
                Target::Expr(e) => {
                    // the shape is the focus node of its target expression
                    let shape_node = self.shapes.shapes[si].node.clone();
                    let focus = self.lit_id(&shape_node);
                    let mut cx = Cx::default();
                    self.eval(e, focus, &Scope::default(), &mut cx)?
                }
                Target::Class(c) => self.data.instances_checked(self.id(c), check)?,
                Target::SubjectsOf(p) => self.data.subjects_of_checked(self.id(p), check)?,
                Target::ObjectsOf(p) => self.data.objects_of_checked(self.id(p), check)?,
                Target::Where(w) => {
                    let mut cx = Cx::default();
                    let mut out = Vec::new();
                    for (i, n) in self.candidates(w)?.into_iter().enumerate() {
                        if i % 256 == 0 {
                            self.check_limits()?;
                        }
                        if self.conforms(w, n, &mut cx)? {
                            out.push(n);
                        }
                    }
                    out
                }
            };
            for n in nodes {
                self.check_limits()?;
                if seen.insert(n) {
                    out.push(n);
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn is_target(&self, si: ShapeId, f: Id) -> Result<bool> {
        let check = || self.check_data_scan();
        for t in &self.shapes.shapes[si].targets {
            self.check_limits()?;
            let hit = match *t {
                Target::Node(t) => self.id(t) == f,
                Target::Expr(e) => {
                    let shape_node = self.shapes.shapes[si].node.clone();
                    let focus = self.lit_id(&shape_node);
                    self.eval(e, focus, &Scope::default(), &mut Cx::default())?
                        .contains(&f)
                }
                Target::Class(c) => self.data.is_instance_checked(f, self.id(c), check)?,
                Target::SubjectsOf(p) => {
                    !self.data.objects_checked(f, self.id(p), check)?.is_empty()
                }
                Target::ObjectsOf(p) => {
                    !self.data.subjects_checked(self.id(p), f, check)?.is_empty()
                }
                // a node that conforms is one of the candidates; those of a narrowed
                // set are nodes of the data graph
                Target::Where(w) => {
                    let narrowed = !matches!(
                        self.shapes.candidates(w),
                        Candidates::All | Candidates::Terms(_)
                    );
                    (narrowed || self.is_node(f)?) && self.conforms(w, f, &mut Cx::default())?
                }
            };
            if hit {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The nodes that may conform to shape `si` (see [`Shapes::candidates`]).
    pub(crate) fn candidates(&self, si: ShapeId) -> Result<Vec<Id>> {
        let check = || self.check_data_scan();
        let pred = |p: &NamedNode| {
            self.data
                .snap
                .lookup_iri(p.as_str())
                .unwrap_or(Id::local(u64::MAX >> 8))
        };
        Ok(match self.shapes.candidates(si) {
            Candidates::All => self.data.nodes_checked(check)?,
            Candidates::Instances(c) => self.data.instances_checked(self.id(c), check)?,
            Candidates::Terms(ts) => {
                let mut out = Vec::new();
                for t in ts {
                    self.check_limits()?;
                    let id = self.id(t);
                    if self.is_node(id)? && !out.contains(&id) {
                        out.push(id);
                    }
                }
                out
            }
            Candidates::SubjectsOf(p) => self.data.subjects_of_checked(pred(&p), check)?,
            Candidates::ObjectsOf(p) => self.data.objects_of_checked(pred(&p), check)?,
        })
    }

    /// Whether `n` is a node of the data graph (the subject or object of a triple).
    fn is_node(&self, n: Id) -> Result<bool> {
        Ok(self.data.has_node_checked(n, || self.check_data_scan())?)
    }

    /// Value nodes of a shape for a focus node.
    pub fn value_nodes(&self, si: ShapeId, focus: Id) -> Result<Vec<Id>> {
        Ok(self.value_nodes_cached(si, focus)?.into_vec())
    }

    /// Value nodes of a shape for a focus node, reusing bounded suffix/closure cache
    /// slices without copying on cache hits.
    pub(crate) fn value_nodes_cached(&self, si: ShapeId, focus: Id) -> Result<PathValues> {
        if let Some(sub) = self.shape_subpaths[si]
            && !self.has_result_cap()
            && self.path_cache.is_enabled()
            // the cached traversal polls once per block of rows, and a meter counts each
            && self.controls.meter.is_none()
        {
            return self.eval_subpath(sub, focus);
        }
        match &self.paths[si] {
            Some(path) => Ok(PathValues::Owned(self.eval_path(path, focus)?)),
            None => Ok(PathValues::Owned(vec![focus])),
        }
    }

    /// Evaluate `shnex:pathValues` on the original deterministic traversal order because
    /// ordered node expressions (`shnex:limit`, `shnex:offset`, `shnex:findFirst`) observe
    /// the returned sequence order.
    pub(crate) fn eval_expr_path(&self, expr_idx: usize, node: Id) -> Result<Vec<Id>> {
        match &self.expr_paths[expr_idx] {
            Some(path) => self.eval_path(path, node),
            None => Ok(Vec::new()),
        }
    }

    fn eval_subpath(&self, sub: SubPathId, node: Id) -> Result<PathValues> {
        if !self.controls.active() {
            return eval_subpath_checked(
                &self.path_arena,
                &self.path_cache,
                sub,
                self.data,
                node,
                &|| Ok(()),
            );
        }
        eval_subpath_checked(
            &self.path_arena,
            &self.path_cache,
            sub,
            self.data,
            node,
            &|| self.check_data_scan(),
        )
    }

    pub(crate) fn eval_path(&self, path: &CPath, node: Id) -> Result<Vec<Id>> {
        if !self.controls.active() {
            return path.eval(self.data, node);
        }
        path.eval_checked(self.data, node, || self.check_data_scan())
    }

    pub(crate) fn validate_focus(
        &self,
        si: ShapeId,
        focus: Id,
        out: &mut Out,
        cx: &mut Cx,
    ) -> Result<()> {
        let shape = &self.shapes.shapes[si];
        if self.deactivated_at(si, focus, cx)? {
            return Ok(());
        }
        let values =
            if shape.path.is_some() && (shape.values.is_some() || shape.default_value.is_some()) {
                let base = self.value_nodes(si, focus)?;
                PathValues::Owned(self.extend_values(si, focus, base, cx)?)
            } else {
                self.value_nodes_cached(si, focus)?
            };
        for c in &shape.constraints {
            self.check(si, c, focus, values.as_slice(), out, cx)?;
            if out.stop() {
                break;
            }
        }
        Ok(())
    }

    fn objects(&self, subject: Id, predicate: Id) -> sparkles_core::Result<Vec<Id>> {
        if self.controls.active() {
            self.data
                .objects_checked(subject, predicate, || self.check_data_scan())
        } else {
            self.data.objects(subject, predicate)
        }
    }

    /// Does `v` conform to shape `si`?
    pub(crate) fn conforms(&self, si: ShapeId, v: Id, cx: &mut Cx) -> Result<bool> {
        self.check_limits()?;
        if cx.stack.contains(&(si, v)) || self.deactivated_at(si, v, cx)? {
            return Ok(true);
        }
        if cx.stack.len() > 512 {
            bail!(
                "shape recursion too deep at {}",
                self.shapes.shapes[si].node
            );
        }
        let memo_eligible = self.strat.is_memo_eligible(si, &cx.stack);
        #[cfg(test)]
        let skip_memo_read = control_tests::conformance_probe_armed();
        #[cfg(not(test))]
        let skip_memo_read = false;

        if memo_eligible
            && !skip_memo_read
            && let Some(cached) = self.conforms_memo.get(si, v)
            && cx.stack.len() + cached.subdepth() <= 512
        {
            cx.note_peak_depth(cx.stack.len() + cached.subdepth());
            return Ok(cached.conforms());
        }

        let base_depth = cx.stack.len();
        let prev_peak = cx.peak_stack_len;
        cx.peak_stack_len = base_depth + 1;
        cx.stack.push((si, v));
        let mut out = Out::probe();
        #[cfg(test)]
        control_tests::observe_conformance_probe();
        let r = self.validate_focus(si, v, &mut out, cx);
        cx.stack.pop();
        let sub_peak = cx.peak_stack_len;
        cx.peak_stack_len = prev_peak.max(sub_peak);
        r?;
        self.check_limits()?;
        let ok = !out.failed;
        if memo_eligible {
            let subdepth = if !self.strat.reaches_cycle(si) {
                self.strat.max_depth(si)
            } else {
                sub_peak.saturating_sub(base_depth)
            };
            self.conforms_memo
                .insert(si, v, CachedConform::new(ok, subdepth));
        }
        Ok(ok)
    }

    /// Record a result (ids are decoded only when results are collected).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn report(
        &self,
        out: &mut Out,
        si: ShapeId,
        focus: Id,
        path: RPath,
        value: Option<Id>,
        component: NamedNode,
        source_constraint: Option<Term>,
        messages: impl FnOnce() -> Vec<Literal>,
    ) -> Result<()> {
        out.failed = true;
        if !out.collect {
            return Ok(());
        }
        let focus = self.term(focus)?;
        let value = value.map(|v| self.term(v)).transpose()?;
        let shape = &self.shapes.shapes[si];
        let messages = if shape.messages.is_empty() {
            messages()
        } else {
            shape.messages.clone()
        };
        self.push(
            out,
            si,
            focus,
            path,
            value,
            component,
            source_constraint,
            messages,
            String::new,
        )
    }

    /// Record a result given as terms. `messages` take precedence over the shape's
    /// `sh:message`; if both are empty, `default` is used.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push(
        &self,
        out: &mut Out,
        si: ShapeId,
        focus: Term,
        path: RPath,
        value: Option<Term>,
        component: NamedNode,
        source_constraint: Option<Term>,
        messages: Vec<Literal>,
        default: impl FnOnce() -> String,
    ) -> Result<()> {
        out.failed = true;
        if !out.collect {
            return Ok(());
        }
        let shape = &self.shapes.shapes[si];
        let result_path = match path {
            RPath::None => None,
            RPath::Shape => shape.path.clone(),
            RPath::Pred(p) => match self.term(p)? {
                Term::NamedNode(n) => Some(PropertyPath::Predicate(n)),
                _ => None,
            },
            RPath::Path(p) => Some(p),
        };
        let messages = if !messages.is_empty() {
            messages
        } else if !shape.messages.is_empty() {
            shape.messages.clone()
        } else {
            let d = default();
            if d.is_empty() { Vec::new() } else { msg(d) }
        };
        let result = ValidationResult {
            focus_node: focus,
            result_path,
            value,
            source_shape: shape.node.clone(),
            source_constraint_component: component,
            source_constraint,
            severity: shape.severity.clone(),
            messages,
            details: Vec::new(),
        };
        self.admit_result(&result)?;
        out.results.push(result);
        Ok(())
    }

    /// Attach details to the result just recorded (when results are collected).
    fn attach_details(out: &mut Out, details: Vec<ValidationResult>) {
        if out.collect
            && let Some(r) = out.results.last_mut()
        {
            r.details = details;
        }
    }

    /// The members of `head` if it is a SHACL list (SHACL 1.2 Core, "SHACL Lists"):
    /// `rdf:nil` without `rdf:first` or `rdf:rest`, or an IRI or blank node with exactly
    /// one `rdf:first` and one `rdf:rest` whose value is a SHACL list, without a cycle.
    /// `None` when it is not one, or longer than [`MAX_LIST_MEMBERS`].
    pub(crate) fn shacl_list(&self, head: Id) -> Result<Option<Vec<Id>>> {
        if matches!(self.term(head)?, Term::Literal(_) | Term::Triple(_)) {
            return Ok(None);
        }
        let (first, rest, nil) = (self.data.rdf_first, self.data.rdf_rest, self.data.rdf_nil);
        let mut members = Vec::new();
        let mut seen = FxHashSet::default();
        let mut n = head;
        loop {
            if !seen.insert(n) || members.len() > MAX_LIST_MEMBERS {
                return Ok(None);
            }
            if members.len() % 4096 == 4095 {
                self.check_limits()?;
            }
            let firsts = self.objects(n, first)?;
            let rests = self.objects(n, rest)?;
            if n == nil {
                return Ok((firsts.is_empty() && rests.is_empty()).then_some(members));
            }
            let ([f], [r]) = (&firsts[..], &rests[..]) else {
                return Ok(None);
            };
            members.push(*f);
            n = *r;
        }
    }

    /// Report a value node that is not a SHACL list, for a list constraint.
    fn not_a_list(
        &self,
        out: &mut Out,
        si: ShapeId,
        focus: Id,
        path: RPath,
        v: Id,
        component: NamedNode,
    ) -> Result<()> {
        let name = component
            .as_str()
            .strip_prefix(crate::vocab::SH_NS)
            .unwrap_or(component.as_str())
            .trim_end_matches("ConstraintComponent")
            .to_string();
        self.report(out, si, focus, path, Some(v), component, None, || {
            msg(format!("{name}: {} is not a SHACL list", self.show(v)))
        })
    }

    pub(crate) fn show(&self, id: Id) -> String {
        self.data
            .term(id)
            .map(|t| t.to_string())
            .unwrap_or_else(|| format!("{id:?}"))
    }

    fn lexical(&self, id: Id) -> Result<Option<String>> {
        Ok(match self.term(id)? {
            Term::NamedNode(n) => Some(n.into_string()),
            Term::Literal(l) => Some(l.value().to_string()),
            Term::BlankNode(_) | Term::Triple(_) => None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check(
        &self,
        si: ShapeId,
        c: &Constraint,
        focus: Id,
        values: &[Id],
        out: &mut Out,
        cx: &mut Cx,
    ) -> Result<()> {
        let shape = &self.shapes.shapes[si];
        let path = || {
            if shape.path.is_some() {
                RPath::Shape
            } else {
                RPath::None
            }
        };
        let comp = || c.component();
        // per value node checks
        macro_rules! each_value {
            ($v:ident, $ok:expr, $msg:expr) => {
                for &$v in values {
                    if !$ok {
                        self.report(out, si, focus, path(), Some($v), comp(), None, || msg($msg))?;
                        if out.stop() {
                            return Ok(());
                        }
                    }
                }
            };
        }
        match c {
            Constraint::Class(cls) => {
                let cid = self.id(*cls);
                each_value!(
                    v,
                    if self.controls.active() {
                        self.data
                            .is_instance_checked(v, cid, || self.check_data_scan())?
                    } else {
                        self.data.is_instance(v, cid)?
                    },
                    format!(
                        "ClassConstraint[{}]: Expected class {} for {}",
                        self.shapes.term(*cls),
                        self.shapes.term(*cls),
                        self.show(v)
                    )
                );
            }
            Constraint::Datatype(dt) => {
                each_value!(
                    v,
                    match self.term(v)? {
                        Term::Literal(l) => l.datatype() == dt.as_ref() && xsd::is_valid(&l),
                        _ => false,
                    },
                    format!(
                        "DatatypeConstraint[{dt}]: Expected {dt} : Actual {}",
                        self.show(v)
                    )
                );
            }
            Constraint::NodeKind(k) => {
                each_value!(
                    v,
                    {
                        let t = self.term(v)?;
                        k.matches(
                            matches!(t, Term::NamedNode(_)),
                            matches!(t, Term::BlankNode(_)),
                            matches!(t, Term::Literal(_)),
                        )
                    },
                    format!(
                        "NodeKind[{}] Expected {} for {}",
                        k.iri(),
                        k.iri(),
                        self.show(v)
                    )
                );
            }
            Constraint::MinCount(n) => {
                if (values.len() as u64) < *n {
                    self.report(out, si, focus, path(), None, comp(), None, || {
                        msg(format!(
                            "minCount[{n}]: Invalid cardinality: expected min {n}: Got count = {}",
                            values.len()
                        ))
                    })?;
                }
            }
            Constraint::MaxCount(n) => {
                if (values.len() as u64) > *n {
                    self.report(out, si, focus, path(), None, comp(), None, || {
                        msg(format!(
                            "maxCount[{n}]: Invalid cardinality: expected max {n}: Got count = {}",
                            values.len()
                        ))
                    })?;
                }
            }
            Constraint::MinExclusive(t, p)
            | Constraint::MinInclusive(t, p)
            | Constraint::MaxExclusive(t, p)
            | Constraint::MaxInclusive(t, p) => {
                let (name, accept): (&str, fn(Ordering) -> bool) = match c {
                    Constraint::MinExclusive(..) => ("MinExclusive", |o| o == Ordering::Greater),
                    Constraint::MinInclusive(..) => ("MinInclusive", |o| o != Ordering::Less),
                    Constraint::MaxExclusive(..) => ("MaxExclusive", |o| o == Ordering::Less),
                    _ => ("MaxInclusive", |o| o != Ordering::Greater),
                };
                each_value!(
                    v,
                    matches!(value::compare(&self.value(v)?, p), Ok(Some(o)) if accept(o)),
                    format!("{name}[{t}]: value {} not in range", self.show(v))
                );
            }
            Constraint::MinLength(n) | Constraint::MaxLength(n) => {
                let min = matches!(c, Constraint::MinLength(_));
                each_value!(
                    v,
                    match self.lexical(v)? {
                        Some(s) => {
                            let len = s.chars().count() as u64;
                            if min { len >= *n } else { len <= *n }
                        }
                        None => false,
                    },
                    format!(
                        "{}[{n}]: String too {}: {}",
                        if min {
                            "MinLengthConstraint"
                        } else {
                            "MaxLengthConstraint"
                        },
                        if min { "short" } else { "long" },
                        self.show(v)
                    )
                );
            }
            Constraint::Pattern(p) => {
                each_value!(
                    v,
                    match self.lexical(v)? {
                        Some(s) => p.regex.is_match(&s),
                        None => false,
                    },
                    format!("Pattern[{}]: Does not match: {}", p.pattern, self.show(v))
                );
            }
            Constraint::LanguageIn(langs) => {
                each_value!(
                    v,
                    match self.term(v)? {
                        Term::Literal(l) => match l.language() {
                            Some(tag) => langs.iter().any(|r| lang_matches(tag, r)),
                            None => false,
                        },
                        _ => false,
                    },
                    format!(
                        "LanguageInConstraint[{}]: {} not in allowed languages",
                        langs.join(", "),
                        self.show(v)
                    )
                );
            }
            Constraint::UniqueLang => {
                let mut counts: Vec<(String, usize)> = Vec::new();
                for &v in values {
                    if let Term::Literal(l) = self.term(v)?
                        && let Some(tag) = l.language()
                    {
                        let tag = tag.to_ascii_lowercase();
                        match counts.iter_mut().find(|(t, _)| *t == tag) {
                            Some(e) => e.1 += 1,
                            None => counts.push((tag, 1)),
                        }
                    }
                }
                for (tag, n) in counts {
                    if n > 1 {
                        self.report(out, si, focus, path(), None, comp(), None, || {
                            msg(format!(
                                "UniqueLangConstraint: Multiple values with language tag \"{tag}\""
                            ))
                        })?;
                    }
                }
            }
            Constraint::Equals(p) => {
                let others = self.objects(focus, self.id(*p))?;
                let pt = self.shapes.term(*p);
                for &v in values {
                    if !others.contains(&v) {
                        self.report(out, si, focus, path(), Some(v), comp(), None, || {
                            msg(format!(
                                "Equals[{pt}]: not equal: value node {} is not in {pt}",
                                self.show(v)
                            ))
                        })?;
                    }
                }
                for &o in &others {
                    if !values.contains(&o) {
                        self.report(out, si, focus, path(), Some(o), comp(), None, || {
                            msg(format!(
                                "Equals[{pt}]: not equal: {pt} value {} is not a value node",
                                self.show(o)
                            ))
                        })?;
                    }
                }
            }
            Constraint::Disjoint(p) => {
                let others = self.objects(focus, self.id(*p))?;
                let pt = self.shapes.term(*p);
                each_value!(
                    v,
                    !others.contains(&v),
                    format!("Disjoint[{pt}]: not disjoint: {} is in {pt}", self.show(v))
                );
            }
            Constraint::LessThan(p) | Constraint::LessThanOrEquals(p) => {
                let or_eq = matches!(c, Constraint::LessThanOrEquals(_));
                let others = self.objects(focus, self.id(*p))?;
                let pt = self.shapes.term(*p);
                for &v in values {
                    let vv = self.value(v)?;
                    for &o in &others {
                        let ok = match value::compare(&vv, &self.value(o)?) {
                            Ok(Some(Ordering::Less)) => true,
                            Ok(Some(Ordering::Equal)) => or_eq,
                            _ => false,
                        };
                        if !ok {
                            self.report(out, si, focus, path(), Some(v), comp(), None, || {
                                msg(format!(
                                    "{}[{pt}]: value node {} is not {} {}",
                                    if or_eq {
                                        "LessThanOrEquals"
                                    } else {
                                        "LessThan"
                                    },
                                    self.show(v),
                                    if or_eq {
                                        "less than or equal to"
                                    } else {
                                        "less than"
                                    },
                                    self.show(o)
                                ))
                            })?;
                            if out.stop() {
                                return Ok(());
                            }
                        }
                    }
                }
            }
            Constraint::Not(s) => {
                for &v in values {
                    if self.conforms(*s, v, cx)? {
                        self.report(out, si, focus, path(), Some(v), comp(), None, || {
                            msg(format!(
                                "Not[{}] at focusNode {}",
                                self.shapes.shapes[*s].node,
                                self.show(v)
                            ))
                        })?;
                        if out.stop() {
                            return Ok(());
                        }
                    }
                }
            }
            Constraint::And(ss) | Constraint::Or(ss) | Constraint::Xone(ss) => {
                for &v in values {
                    let mut n = 0usize;
                    for &s in ss {
                        if self.conforms(s, v, cx)? {
                            n += 1;
                        } else if matches!(c, Constraint::And(_)) {
                            break;
                        }
                        if matches!(c, Constraint::Or(_)) && n > 0 {
                            break;
                        }
                    }
                    let (ok, name) = match c {
                        Constraint::And(_) => (n == ss.len(), "And"),
                        Constraint::Or(_) => (n > 0, "Or"),
                        _ => (n == 1, "Xone"),
                    };
                    if !ok {
                        self.report(out, si, focus, path(), Some(v), comp(), None, || {
                            msg(format!("{name} at focusNode {}", self.show(v)))
                        })?;
                        if out.stop() {
                            return Ok(());
                        }
                    }
                }
            }
            Constraint::Node(s) => {
                for &v in values {
                    if !self.conforms(*s, v, cx)? {
                        self.report(out, si, focus, path(), Some(v), comp(), None, || {
                            msg(format!(
                                "Node[{}] at focusNode {}",
                                self.shapes.shapes[*s].node,
                                self.show(v)
                            ))
                        })?;
                        if out.stop() {
                            return Ok(());
                        }
                    }
                }
            }
            Constraint::Property(ps) => {
                for &v in values {
                    if cx.stack.contains(&(*ps, v)) {
                        continue;
                    }
                    cx.stack.push((*ps, v));
                    cx.note_peak_depth(cx.stack.len());
                    let r = self.validate_focus(*ps, v, out, cx);
                    cx.stack.pop();
                    r?;
                    if out.stop() {
                        return Ok(());
                    }
                }
            }
            Constraint::QualifiedMin(q) | Constraint::QualifiedMax(q) => {
                let n = self.qualified_count(q, values, cx)?;
                let (fail, text) = match c {
                    Constraint::QualifiedMin(_) => {
                        let m = q.min.unwrap_or(0);
                        (
                            n < m,
                            format!(
                                "QualifiedValueShape[{}]: Expected at least {m} values conforming to the qualified value shape, got {n}",
                                self.shapes.shapes[q.shape].node
                            ),
                        )
                    }
                    _ => {
                        let m = q.max.unwrap_or(u64::MAX);
                        (
                            n > m,
                            format!(
                                "QualifiedValueShape[{}]: Expected at most {m} values conforming to the qualified value shape, got {n}",
                                self.shapes.shapes[q.shape].node
                            ),
                        )
                    }
                };
                if fail {
                    self.report(out, si, focus, path(), None, comp(), None, || msg(text))?;
                }
            }
            Constraint::Closed { allowed, .. } => {
                let allowed: Vec<Id> = allowed.iter().map(|t| self.id(*t)).collect();
                for &v in values {
                    let edges = if self.controls.active() {
                        self.data.out_edges_checked(v, || self.check_data_scan())?
                    } else {
                        self.data.out_edges(v)?
                    };
                    for (p, o) in edges {
                        if !allowed.contains(&p) {
                            self.report(
                                out,
                                si,
                                focus,
                                RPath::Pred(p),
                                Some(o),
                                comp(),
                                None,
                                || {
                                    msg(format!(
                                        "Closed[{}] Property {} : Object {}",
                                        allowed
                                            .iter()
                                            .map(|a| self.show(*a))
                                            .collect::<Vec<_>>()
                                            .join(" "),
                                        self.show(p),
                                        self.show(o)
                                    ))
                                },
                            )?;
                            if out.stop() {
                                return Ok(());
                            }
                        }
                    }
                }
            }
            Constraint::HasValue(t) => {
                let want = self.id(*t);
                if !values.contains(&want) {
                    self.report(out, si, focus, path(), None, comp(), None, || {
                        msg(format!("HasValue[{}]", self.shapes.term(*t)))
                    })?;
                }
            }
            Constraint::In(ts) => {
                let allowed: Vec<Id> = ts.iter().map(|t| self.id(*t)).collect();
                each_value!(
                    v,
                    allowed.contains(&v),
                    format!(
                        "InConstraint[{}] : Expected one of the list : {}",
                        ts.iter()
                            .map(|t| self.shapes.term(*t).to_string())
                            .collect::<Vec<_>>()
                            .join(", "),
                        self.show(v)
                    )
                );
            }
            Constraint::Sparql(sc) => {
                self.check_sparql(si, sc, focus, out)?;
            }
            Constraint::MemberShape(s) => {
                for &v in values {
                    let Some(members) = self.shacl_list(v)? else {
                        self.not_a_list(out, si, focus, path(), v, comp())?;
                        if out.stop() {
                            return Ok(());
                        }
                        continue;
                    };
                    let mut failing = Vec::new();
                    for &m in &members {
                        if !self.conforms(*s, m, cx)? {
                            failing.push(m);
                            if !out.collect {
                                break;
                            }
                        }
                    }
                    if failing.is_empty() {
                        continue;
                    }
                    let n = failing.len();
                    self.report(out, si, focus, path(), Some(v), comp(), None, || {
                        msg(format!(
                            "MemberShape[{}]: {n} member{} of {} do{} not conform",
                            self.shapes.shapes[*s].node,
                            if n == 1 { "" } else { "s" },
                            self.show(v),
                            if n == 1 { "es" } else { "" },
                        ))
                    })?;
                    if out.stop() {
                        return Ok(());
                    }
                    // the details: each failing member's results against the member shape
                    let mut details = Vec::new();
                    for m in failing {
                        let mut sub = Out::collect();
                        cx.stack.push((*s, m));
                        cx.note_peak_depth(cx.stack.len());
                        let r = self.validate_focus(*s, m, &mut sub, cx);
                        cx.stack.pop();
                        r?;
                        details.extend(sub.results);
                    }
                    Self::attach_details(out, details);
                }
            }
            Constraint::MinListLength(n) | Constraint::MaxListLength(n) => {
                let min = matches!(c, Constraint::MinListLength(_));
                for &v in values {
                    let Some(members) = self.shacl_list(v)? else {
                        self.not_a_list(out, si, focus, path(), v, comp())?;
                        if out.stop() {
                            return Ok(());
                        }
                        continue;
                    };
                    let len = members.len() as u64;
                    if (min && len < *n) || (!min && len > *n) {
                        self.report(out, si, focus, path(), Some(v), comp(), None, || {
                            msg(format!(
                                "{}[{n}]: {} has {len} member{}",
                                if min {
                                    "MinListLength"
                                } else {
                                    "MaxListLength"
                                },
                                self.show(v),
                                if len == 1 { "" } else { "s" },
                            ))
                        })?;
                        if out.stop() {
                            return Ok(());
                        }
                    }
                }
            }
            Constraint::UniqueMembers(unique) => {
                for &v in values {
                    let Some(members) = self.shacl_list(v)? else {
                        self.not_a_list(out, si, focus, path(), v, comp())?;
                        if out.stop() {
                            return Ok(());
                        }
                        continue;
                    };
                    if !unique {
                        continue;
                    }
                    // each repeated member once, in the order of its first repeat
                    let mut seen = FxHashSet::default();
                    let mut repeated = Vec::new();
                    for &m in &members {
                        if !seen.insert(m) && !repeated.contains(&m) {
                            repeated.push(m);
                        }
                    }
                    if repeated.is_empty() {
                        continue;
                    }
                    self.report(out, si, focus, path(), Some(v), comp(), None, || {
                        msg(format!(
                            "UniqueMembers: {} repeats {}",
                            self.show(v),
                            repeated
                                .iter()
                                .map(|m| self.show(*m))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))
                    })?;
                    if out.stop() {
                        return Ok(());
                    }
                    if out.collect {
                        let mut sub = Out::collect();
                        for m in repeated {
                            self.report(
                                &mut sub,
                                si,
                                focus,
                                path(),
                                Some(m),
                                comp(),
                                None,
                                || {
                                    msg(format!(
                                        "UniqueMembers: {} occurs more than once in {}",
                                        self.show(m),
                                        self.show(v)
                                    ))
                                },
                            )?;
                        }
                        Self::attach_details(out, sub.results);
                    }
                }
            }
            Constraint::Component(cc) => {
                self.check_component(si, cc, focus, values, out)?;
            }
            Constraint::Expression(e) => {
                // for each value node v, the expression evaluated at the focus node with
                // `value` bound to v must give exactly ( true )
                let source = Some(self.shapes.expr_nodes[*e].clone());
                for &v in values {
                    let r = self.eval(*e, focus, &Scope::with_var("value", v), cx)?;
                    if !self.only_true(&r)? {
                        self.report(
                            out,
                            si,
                            focus,
                            path(),
                            Some(v),
                            comp(),
                            source.clone(),
                            || {
                                msg(format!(
                                    "Expression {} does not give true for {}",
                                    self.shapes.expr_nodes[*e],
                                    self.show(v)
                                ))
                            },
                        )?;
                        if out.stop() {
                            return Ok(());
                        }
                    }
                }
            }
            Constraint::NodeByExpression(e) => {
                for &v in values {
                    let computed = self.eval(*e, v, &Scope::default(), cx)?;
                    for s in computed {
                        let term = self.term(s)?;
                        // a node no shape declaration describes has no constraints
                        let Some(&target) = self.shapes.by_node.get(&term) else {
                            continue;
                        };
                        if !self.conforms(target, v, cx)? {
                            self.report(
                                out,
                                si,
                                focus,
                                path(),
                                Some(v),
                                comp(),
                                Some(term.clone()),
                                || {
                                    msg(format!(
                                        "NodeByExpression[{term}] at focusNode {}",
                                        self.show(v)
                                    ))
                                },
                            )?;
                            if out.stop() {
                                return Ok(());
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn qualified_count(&self, q: &Qualified, values: &[Id], cx: &mut Cx) -> Result<u64> {
        let mut n = 0u64;
        'values: for &v in values {
            if !self.conforms(q.shape, v, cx)? {
                continue;
            }
            if q.disjoint {
                for &s in &q.siblings {
                    if self.conforms(s, v, cx)? {
                        continue 'values;
                    }
                }
            }
            n += 1;
        }
        Ok(n)
    }
}

/// SPARQL `langMatches` (RFC 4647 basic filtering).
pub(crate) fn lang_matches(tag: &str, range: &str) -> bool {
    if range == "*" {
        return !tag.is_empty();
    }
    let (tag, range) = (tag.to_ascii_lowercase(), range.to_ascii_lowercase());
    tag == range || (tag.starts_with(&range) && tag.as_bytes().get(range.len()) == Some(&b'-'))
}

#[cfg(test)]
#[path = "validate_control_tests.rs"]
mod control_tests;
