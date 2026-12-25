//! Incremental write-time validation (C10 §6.2): which focus nodes a write can affect.
//!
//! Evaluating a shape at a focus node `f` reads edges of the data graph: the edges of
//! its path, `rdf:type` edges for `sh:class` and class targets, the edges `sh:equals`
//! and its siblings compare with, every outgoing edge of the value nodes of a closed
//! shape, and the same again for every shape it refers to, at that shape's focus. Each
//! such read is a *dependency* `(π, p, dir)`: the edges with predicate `p` (or any, for
//! `*`) whose subject (`out`) or object (`in`) is a node `π` reaches from `f`.
//!
//! A changed triple `(s, p, o)` can change the result at `f` only if some dependency
//! reads it, that is if `s` (or `o`) is in `π(f)` for a dependency on `p`. The nodes `f`
//! with `x ∈ π(f)` are those the reversed path `^π` reaches from `x`. They are computed
//! in the state before the write and in the state after it, because the first changed
//! edge on the way from `f` is reached over unchanged edges, so it is reached in both.
//! Validating the shape on those nodes (those its targets select, in each state) finds
//! every result the write can add or remove; the results at every other focus node are
//! the same before and after.
//!
//! A SHACL-SPARQL constraint or component reads what its query's patterns match from the
//! focus node, when every pattern is anchored there ([`crate::localize`]). A
//! `sh:targetWhere` target reads what conformance to its shape reads at the focus node,
//! and every edge of the node when the shape does not narrow the nodes that may conform
//! (membership in the data graph's nodes then decides).
//!
//! Shapes this cannot localize are validated in full: shapes with SHACL-SPARQL
//! constraints or components whose queries may read anything. Recursive references
//! close their read paths when the analysis returns to the repeated shape.

mod affected;
pub(crate) mod analysis_control;
pub(crate) mod bounded;
mod query_reads;
mod targets;
pub use affected::{
    AffectedLimits, shapes_for_class_bounded, shapes_for_node_bounded, validate_affected,
};

use crate::data::DataGraph;
use crate::nodeexpr::{Expr, ExprId};
use crate::path::{CPath, PropertyPath};
use crate::shapes::{Candidates, Constraint, ShapeId, Shapes, Target};
use crate::vocab::{rdf, rdfs};
use oxrdf::{NamedNode, Term};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::Id;
use sparkles_core::store::Snapshot;

/// Group an admitted batch of effective changes by triple without discarding
/// graph identity or direction. Callers select the input graphs before grouping.
/// Reasoning needs every graph transition for provenance. Validation needs a
/// single invalidation per group, even for a move between selected graphs.
#[doc(hidden)]
pub fn graph_changes(changes: &mut [([Id; 4], bool)]) -> impl Iterator<Item = &[([Id; 4], bool)]> {
    changes.sort_unstable_by_key(|(quad, _)| *quad);
    changes.chunk_by(|(a, _), (b, _)| a[..3] == b[..3])
}

/// Why a write, or a shape, is validated in full (the `reason` label of
/// `sparkles_validation_fallbacks_total`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fallback {
    /// the validation state of the head is unknown, or (strict `reject`) not conforming
    Baseline,
    /// the shapes changed
    Shapes,
    /// `rdfs:subClassOf` changed while a shape reads classes, and the classes it changes
    /// have too many instances
    Subclass,
    /// a shape has a SHACL-SPARQL constraint or component whose query is not anchored at
    /// the focus node, or a node expression that reads the graph away from it
    Sparql,
    /// a bulk write, whose new generation renumbers terms
    Bulk,
    /// too many affected focus nodes, or a reverse traversal visited too many nodes
    Budget,
}

impl Fallback {
    pub const ALL: [Fallback; 6] = [
        Fallback::Baseline,
        Fallback::Shapes,
        Fallback::Subclass,
        Fallback::Sparql,
        Fallback::Bulk,
        Fallback::Budget,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Fallback::Baseline => "baseline",
            Fallback::Shapes => "shapes",
            Fallback::Subclass => "subclass",
            Fallback::Sparql => "sparql",
            Fallback::Bulk => "bulk",
            Fallback::Budget => "budget",
        }
    }
}

/// Limits past which a write is validated in full (C10 §6.2.3 F7).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// affected focus nodes over all shapes
    pub max_focus: usize,
    /// affected focus nodes of one shape, as a share of its focus nodes at the last full
    /// validation …
    pub max_share: f64,
    /// … once there are at least this many
    pub share_floor: usize,
    /// nodes visited by the reverse traversals of one write
    pub max_visit: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            max_focus: 50_000,
            max_share: 0.25,
            share_floor: 512,
            max_visit: 100_000,
        }
    }
}

/// Which side of a changed edge a dependency reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Dir {
    Out,
    In,
    // Unsolved reference to an ancestor during path elimination.
    Cycle(ShapeId),
    // A disconnected SPARQL pattern, indexed in the analyzer's watches.
    Watch(usize),
}

/// One read of a shape's evaluation, relative to its focus node.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Dep {
    /// the path from the focus node to the node whose edges are read (a sequence)
    prefix: Vec<PropertyPath>,
    /// `None`: every predicate
    pred: Option<NamedNode>,
    dir: Dir,
}

impl From<crate::localize::Read> for Dep {
    fn from(r: crate::localize::Read) -> Dep {
        Dep {
            prefix: r.prefix,
            pred: r.pred,
            dir: if r.out { Dir::Out } else { Dir::In },
        }
    }
}

/// Predicates a group of dependencies reads.
#[derive(Clone, Debug, Default)]
struct Preds {
    any: bool,
    set: Vec<NamedNode>,
}

/// The dependencies of a shape that share a prefix.
#[derive(Clone, Debug)]
struct Group {
    prefix: Vec<PropertyPath>,
    out: Preds,
    inn: Preds,
}

/// How a shape with targets is validated incrementally.
#[derive(Clone, Debug)]
enum Plan {
    Local(Vec<Group>),
    Global(Fallback),
}

/// A group of a localized shape: `(shape, index in its plan's groups)`.
type GroupRef = (ShapeId, usize);

/// The groups of the localized shapes indexed by what they read, so that a write
/// visits only the groups that read one of its predicates on the side it changes.
#[derive(Clone, Debug, Default)]
struct Dispatch {
    ids: std::sync::Arc<parking_lot::RwLock<Option<std::sync::Arc<IdDispatch>>>>,
    /// predicate → the groups that read its edges at their subject
    out: FxHashMap<NamedNode, Vec<GroupRef>>,
    /// predicate → the groups that read its edges at their object
    inn: FxHashMap<NamedNode, Vec<GroupRef>>,
    /// the groups that read every outgoing (incoming) edge
    any_out: Vec<GroupRef>,
    any_in: Vec<GroupRef>,
    /// target class → its index in `class_groups`
    class_index: FxHashMap<NamedNode, usize>,
    /// per target class: the focus-node groups of the shapes whose only read of
    /// `rdf:type` at the focus node is their class targets. A changed `(s, rdf:type, D)`
    /// reaches such a group only when `D` is the class or one of its subclasses in the
    /// state before or after the write, because only then can it change whether `s` is
    /// a target, and nothing else the shape reads at the focus node is an `rdf:type`.
    class_groups: Vec<Vec<GroupRef>>,
    /// per shape: the indices of its target classes, when its focus-node group is in
    /// `class_groups` (its `rdf:type` edges are then read through them)
    shape_classes: Vec<Option<Vec<usize>>>,
}

/// Only the generation's immutable vocabulary is cached. A write may
/// reuse a rolled-back delta slot, so delta predicates always use the
/// current snapshot's lexical lookup.
#[derive(Debug)]
struct IdDispatch {
    generation: u64,
    predicates: FxHashMap<Id, (NamedNode, bool, bool)>,
}

impl Dispatch {
    fn ids(
        &self,
        view: &Snapshot,
        check: &impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<std::sync::Arc<IdDispatch>> {
        let generation = view.generation.uid;
        if let Some(ids) = self
            .ids
            .read()
            .as_ref()
            .filter(|ids| ids.generation == generation)
        {
            return Ok(ids.clone());
        }
        let mut predicates = FxHashMap::default();
        for name in self.out.keys().chain(self.inn.keys()) {
            check()?;
            if let Some(id) = view.lookup_iri(name.as_str())
                && id.tag() == sparkles_core::id::Tag::Vocab
            {
                predicates.insert(
                    id,
                    (
                        name.clone(),
                        self.out.contains_key(name),
                        self.inn.contains_key(name),
                    ),
                );
            }
        }
        let ids = std::sync::Arc::new(IdDispatch {
            generation,
            predicates,
        });
        *self.ids.write() = Some(ids.clone());
        Ok(ids)
    }

    fn new(plans: &[Option<Plan>], class_only: &[Option<Vec<NamedNode>>]) -> Dispatch {
        let mut d = Dispatch {
            shape_classes: vec![None; plans.len()],
            ..Dispatch::default()
        };
        for (si, plan) in plans.iter().enumerate() {
            let Some(Plan::Local(groups)) = plan else {
                continue;
            };
            let classes = class_only.get(si).and_then(Option::as_ref);
            for (gi, g) in groups.iter().enumerate() {
                let focus_types = classes.is_some() && g.prefix.is_empty() && !g.out.any;
                if g.out.any {
                    d.any_out.push((si, gi));
                } else {
                    for p in &g.out.set {
                        if focus_types && p.as_ref() == rdf::TYPE {
                            continue;
                        }
                        d.out.entry(p.clone()).or_default().push((si, gi));
                    }
                }
                if g.inn.any {
                    d.any_in.push((si, gi));
                } else {
                    for p in &g.inn.set {
                        d.inn.entry(p.clone()).or_default().push((si, gi));
                    }
                }
                if focus_types {
                    let mut indices = Vec::new();
                    for c in classes.into_iter().flatten() {
                        let next = d.class_groups.len();
                        let ci = *d.class_index.entry(c.clone()).or_insert(next);
                        if ci == next {
                            d.class_groups.push(Vec::new());
                        }
                        // the groups are visited in order, so a repeat is the last one
                        let v = &mut d.class_groups[ci];
                        if v.last() != Some(&(si, gi)) {
                            v.push((si, gi));
                        }
                        indices.push(ci);
                    }
                    indices.sort_unstable();
                    indices.dedup();
                    d.shape_classes[si] = Some(indices);
                }
            }
        }
        d
    }
}

/// The changed triples of a write bucketed by what reads them, shared by every group:
/// each group reads the buckets of its predicates (and target classes), so the nodes a
/// write reaches are never materialized per group.
struct Changed<'a> {
    changes: &'a [[Id; 3]],
    /// predicate → the distinct subjects of its changed triples (with a dispatch index,
    /// only for the predicates some group reads at their subject)
    subjects: FxHashMap<NamedNode, Vec<Id>>,
    /// predicate → the distinct objects of its changed triples (with a dispatch index,
    /// only for the predicates some group reads at their object)
    objects: FxHashMap<NamedNode, Vec<Id>>,
    /// changed `rdf:type` class → the distinct subjects typed with it (only for a
    /// dispatch with class targets)
    types: FxHashMap<Id, Vec<Id>>,
    /// target class index → the changed `rdf:type` classes at or below it whose
    /// superclasses were looked up
    class_types: FxHashMap<usize, Vec<Id>>,
    /// the distinct subjects of the changed `rdf:type` classes whose superclasses were
    /// too many to look up: every class target reads them, and only them, so the
    /// classes that were looked up still reach their own targets alone
    overflow: Vec<Id>,
}

fn sort_dedup(
    ids: &mut Vec<Id>,
    check: &impl Fn() -> sparkles_core::Result<()>,
) -> sparkles_core::Result<()> {
    sparkles_budget::sort_checked(ids, check)?;
    let mut count = 0;
    for i in 0..ids.len() {
        check()?;
        if count == 0 || ids[i] != ids[count - 1] {
            ids[count] = ids[i];
            count += 1;
        }
    }
    ids.truncate(count);
    Ok(())
}

/// The buckets of one changed predicate that some group reads.
struct Bucket {
    name: NamedNode,
    subjects: Option<Vec<Id>>,
    objects: Option<Vec<Id>>,
}

impl<'a> Changed<'a> {
    fn new(
        view: &Snapshot,
        changes: &'a [[Id; 3]],
        dispatch: Option<&Dispatch>,
        states: [Option<&DataGraph>; 2],
        max_visit: usize,
        opts: Option<&crate::ValidateOptions>,
    ) -> anyhow::Result<Result<Changed<'a>, Fallback>> {
        let defaults = crate::ValidateOptions::default();
        let check =
            || bounded::check_controls(opts.unwrap_or(&defaults), opts.and_then(|o| o.deadline));
        // per distinct predicate: the sides some group reads, decided once. Without a
        // dispatch index every group is visited, so every side is kept.
        let mut buckets: FxHashMap<Id, Option<Bucket>> = FxHashMap::default();
        let mut types: FxHashMap<Id, Vec<Id>> = FxHashMap::default();
        let classes = dispatch.filter(|d| !d.class_groups.is_empty());
        let ty = classes.and_then(|_| view.lookup_iri(rdf::TYPE.as_str()));
        let mut ids = None;
        for &[s, p, o] in changes {
            check()?;
            let bucket = match buckets.entry(p) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let (name, out, inn) = if let Some(d) = dispatch
                        && p.tag() == sparkles_core::id::Tag::Vocab
                    {
                        if ids.is_none() {
                            ids = Some(d.ids(view, &check)?);
                        }
                        let Some(entry) = ids.as_ref().unwrap().predicates.get(&p) else {
                            e.insert(None);
                            if ty == Some(p) {
                                types.entry(o).or_default().push(s);
                            }
                            continue;
                        };
                        entry.clone()
                    } else {
                        let Some(Term::NamedNode(name)) = view.term(p) else {
                            return Err(sparkles_core::Error::invalid(
                                "invalid SHACL change predicate",
                            )
                            .into());
                        };
                        let (out, inn) = match dispatch {
                            Some(d) => (d.out.contains_key(&name), d.inn.contains_key(&name)),
                            None => (true, true),
                        };
                        (name, out, inn)
                    };
                    e.insert((out || inn).then(|| Bucket {
                        name,
                        subjects: out.then(Vec::new),
                        objects: inn.then(Vec::new),
                    }))
                }
            };
            if let Some(b) = bucket {
                if let Some(v) = &mut b.subjects {
                    v.push(s);
                }
                if let Some(v) = &mut b.objects {
                    v.push(o);
                }
            }
            if ty == Some(p) {
                types.entry(o).or_default().push(s);
            }
        }
        let mut subjects: FxHashMap<NamedNode, Vec<Id>> = FxHashMap::default();
        let mut objects: FxHashMap<NamedNode, Vec<Id>> = FxHashMap::default();
        for bucket in buckets.into_values() {
            check()?;
            let Some(b) = bucket else { continue };
            match (b.subjects, b.objects) {
                (Some(xs), Some(ys)) => {
                    objects.insert(b.name.clone(), ys);
                    subjects.insert(b.name, xs);
                }
                (Some(xs), None) => {
                    subjects.insert(b.name, xs);
                }
                (None, Some(ys)) => {
                    objects.insert(b.name, ys);
                }
                (None, None) => {}
            }
        }
        for v in subjects
            .values_mut()
            .chain(objects.values_mut())
            .chain(types.values_mut())
        {
            sort_dedup(v, &check)?;
        }
        let mut class_types: FxHashMap<usize, Vec<Id>> = FxHashMap::default();
        let mut overflow = Vec::new();
        if let Some(d) = classes {
            // Each class's closure and the routing table are bounded by `max_visit`; a
            // separate write-wide scan budget caps total superclass rows read across all
            // changed types so many wide types cannot multiply scan work.
            let mut entries = 0usize;
            let mut scan_budget = max_visit.saturating_mul(8);
            // Overflow sends a class's subjects to every target. Allocate the
            // shared routing credit in ID order regardless of log or hash order.
            let mut ordered = Vec::with_capacity(types.len());
            for &id in types.keys() {
                check()?;
                ordered.push(id);
            }
            sparkles_budget::sort_checked(&mut ordered, check)?;
            for o in ordered {
                let xs = &types[&o];
                check()?;
                match superclasses(states, o, max_visit, &mut scan_budget, opts)? {
                    SuperScan::Found(cs) => {
                        let mut cis = Vec::new();
                        for c in cs {
                            check()?;
                            let term = view.term(c).ok_or_else(|| {
                                sparkles_core::Error::invalid("missing SHACL class term")
                            })?;
                            if let Term::NamedNode(n) = term
                                && let Some(&ci) = d.class_index.get(&n)
                            {
                                cis.push(ci);
                            }
                        }
                        if entries + cis.len() <= max_visit {
                            entries += cis.len();
                            for ci in cis {
                                check()?;
                                class_types.entry(ci).or_default().push(o);
                            }
                        } else {
                            overflow.extend_from_slice(xs);
                        }
                    }
                    SuperScan::Overflow => overflow.extend_from_slice(xs),
                    SuperScan::Budget => return Ok(Err(Fallback::Budget)),
                }
            }
            sort_dedup(&mut overflow, &check)?;
        }
        Ok(Ok(Changed {
            changes,
            subjects,
            objects,
            types,
            class_types,
            overflow,
        }))
    }

    /// The groups of `d` some change reaches, in shape and group order. Their number is
    /// bounded by the size of the index, not by the number of changes.
    fn reached(
        &self,
        d: &Dispatch,
        check: &impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<std::collections::BTreeSet<GroupRef>> {
        let mut out = std::collections::BTreeSet::new();
        let mut add = |groups: &[GroupRef]| -> sparkles_core::Result<()> {
            for &group in groups {
                check()?;
                out.insert(group);
            }
            Ok(())
        };
        for (buckets, index) in [(&self.subjects, &d.out), (&self.objects, &d.inn)] {
            for n in buckets.keys() {
                check()?;
                if let Some(groups) = index.get(n) {
                    add(groups)?;
                }
            }
        }
        if !self.changes.is_empty() {
            add(&d.any_out)?;
            add(&d.any_in)?;
        }
        if self.overflow.is_empty() {
            for &ci in self.class_types.keys() {
                check()?;
                add(&d.class_groups[ci])?;
            }
        } else {
            for groups in &d.class_groups {
                check()?;
                add(groups)?;
            }
        }
        Ok(out)
    }

    /// Visit the changed nodes group `g` reads (with repeats), `classes` being the
    /// indices of the target classes its `rdf:type` edges are read through; `f`
    /// returns `false` to stop. Returns `false` when stopped.
    fn each_node(
        &self,
        g: &Group,
        classes: Option<&[usize]>,
        check: &impl Fn() -> sparkles_core::Result<()>,
        f: &mut dyn FnMut(Id) -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        let all = |ids: &[Id], f: &mut dyn FnMut(Id) -> anyhow::Result<bool>| {
            for &x in ids {
                if !f(x)? {
                    return Ok(false);
                }
            }
            Ok::<_, anyhow::Error>(true)
        };
        if g.out.any {
            for &[s, _, _] in self.changes {
                if !f(s)? {
                    return Ok(false);
                }
            }
        } else {
            for p in &g.out.set {
                check()?;
                if classes.is_some() && p.as_ref() == rdf::TYPE {
                    continue;
                }
                if let Some(v) = self.subjects.get(p)
                    && !all(v, f)?
                {
                    return Ok(false);
                }
            }
        }
        if g.inn.any {
            for &[_, _, o] in self.changes {
                if !f(o)? {
                    return Ok(false);
                }
            }
        } else {
            for p in &g.inn.set {
                check()?;
                if let Some(v) = self.objects.get(p)
                    && !all(v, f)?
                {
                    return Ok(false);
                }
            }
        }
        if let Some(cs) = classes {
            for ci in cs {
                check()?;
                for o in self.class_types.get(ci).into_iter().flatten() {
                    check()?;
                    if let Some(v) = self.types.get(o)
                        && !all(v, f)?
                    {
                        return Ok(false);
                    }
                }
            }
            if !all(&self.overflow, f)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The incremental analysis of a shapes graph.
#[derive(Clone, Debug, Default)]
pub struct Model {
    globals: Vec<(ShapeId, Fallback)>,
    /// the shapes some of whose targets the analysis for a form check does not localize.
    /// Such a check compares their targets before and after the change.
    dynamic: FxHashSet<ShapeId>,
    /// per shape: `None` for shapes that are not validated on their own (no targets, or
    /// deactivated)
    plans: Vec<Option<Plan>>,
    /// every predicate a validation can read; `None`: any
    reads: Option<FxHashSet<NamedNode>>,
    /// some localized shape reads `rdf:type` with the subclass closure
    uses_classes: bool,
    /// the localized groups by what they read (`None`: every group is checked against
    /// every change, as an analysis under admission control leaves it)
    dispatch: Option<Dispatch>,
    watches: Vec<query_reads::Watch>,
    watched: FxHashMap<NamedNode, Vec<(ShapeId, usize)>>,
}

/// Dependencies of one shape past which it is validated in full (a shapes graph whose
/// references fan out that far is better served by a full validation).
const MAX_DEPS: usize = 4096;

/// The most steps the analysis of one shape's expressions may take. A shared expression
/// is walked once per path that reaches it, so a graph that doubles at every level would
/// otherwise take exponential time while the guard is installed.
const MAX_EXPR_STEPS: usize = 100_000;

struct Analyzer<'a, 'c> {
    shapes: &'a Shapes,
    control: Option<&'c mut dyn FnMut() -> Result<(), Fallback>>,
    memo: Vec<Option<Result<Vec<Dep>, Fallback>>>,
    on_stack: Vec<bool>,
    watches: Vec<query_reads::Watch>,
    depth: usize,
    expansions: usize,
    uses_classes: bool,
    /// steps of `expr_deps` taken for the shape being analyzed
    expr_steps: usize,
}

// Bound expansion even for a dense SCC whose eliminated paths double in size.
fn charge_tree(p: &PropertyPath, left: &mut usize) -> Result<(), Fallback> {
    *left = left.checked_sub(1).ok_or(Fallback::Budget)?;
    use PropertyPath as P;
    match p {
        P::Predicate(_) => Ok(()),
        P::Sequence(v) | P::Alternative(v) => v.iter().try_for_each(|p| charge_tree(p, left)),
        P::Inverse(p) | P::ZeroOrMore(p) | P::OneOrMore(p) | P::ZeroOrOne(p) => {
            charge_tree(p, left)
        }
    }
}

impl Analyzer<'_, '_> {
    fn check(&mut self) -> Result<(), Fallback> {
        match self.control.as_mut() {
            Some(check) => check(),
            None => Ok(()),
        }
    }

    fn query_reads(
        &mut self,
        query: &spargebra::Query,
        anchors: &[(&str, Vec<PropertyPath>)],
    ) -> Result<Vec<Dep>, Fallback> {
        if query.dataset().is_some() {
            return Err(Fallback::Sparql);
        }
        if self.control.is_none() {
            if let Some(reads) = crate::localize::reads(query, anchors) {
                return Ok(reads.into_iter().map(Dep::from).collect());
            }
            return query_reads::split(query, anchors, &mut self.watches, &mut None);
        }
        let reads = match query_reads::reads(query, anchors, &mut self.control)? {
            query_reads::Reads::Local(reads) => Some(reads),
            // the query is unrelated to its focus node, so every target is validated
            query_reads::Reads::Global => return Err(Fallback::Sparql),
            query_reads::Reads::Indirect => {
                crate::localize::reads_controlled(query, anchors, &mut self.control)?
            }
        };
        let Some(reads) = reads else {
            return query_reads::split(query, anchors, &mut self.watches, &mut self.control);
        };
        let mut out = Vec::new();
        for read in reads {
            self.check()?;
            out.push(Dep::from(read));
        }
        Ok(out)
    }

    fn pred(&mut self, t: crate::shapes::Tid) -> Result<Option<NamedNode>, Fallback> {
        match self.shapes.term(t) {
            Term::NamedNode(n) => {
                analysis_control::admit_iri(n, &mut self.control)?;
                Ok(Some(n.clone()))
            }
            _ => Ok(None),
        }
    }

    /// The reads of shape `si` at its focus node.
    fn deps(&mut self, si: ShapeId) -> Result<Vec<Dep>, Fallback> {
        self.check()?;
        if let Some(d) = &self.memo[si] {
            return analysis_control::result(d, &mut self.control);
        }
        if self.on_stack[si] {
            return Ok(vec![Dep {
                prefix: Vec::new(),
                pred: None,
                dir: Dir::Cycle(si),
            }]);
        }
        if self.depth == 0 {
            self.expansions = 0;
        }
        self.expansions += 1;
        if self.depth >= 128 || self.expansions > MAX_EXPR_STEPS {
            return Err(Fallback::Budget);
        }
        self.depth += 1;
        self.on_stack[si] = true;
        // the walk of this shape must not refresh the budget of the walk that reached it
        let saved = std::mem::replace(&mut self.expr_steps, 0);
        let r = self.compute(si);
        self.expr_steps = saved;
        self.on_stack[si] = false;
        self.depth -= 1;
        let mut reads = r?;
        // Solve X = L | P.X by P*.L. Empty loops add no reads. A reference
        // to a different ancestor is still an exit and gets the same prefix.
        // Caching an open equation would reuse that ancestor in another root.
        let mut loops = Vec::new();
        let mut exits = Vec::new();
        let mut open = false;
        for d in reads.drain(..) {
            self.check()?;
            if d.dir == Dir::Cycle(si) {
                if !d.prefix.is_empty() {
                    loops.push(PropertyPath::Sequence(d.prefix));
                }
            } else {
                open |= matches!(d.dir, Dir::Cycle(_));
                exits.push(d);
            }
        }
        if !loops.is_empty() {
            let repeat = PropertyPath::ZeroOrMore(Box::new(PropertyPath::Alternative(loops)));
            let mut left = MAX_EXPR_STEPS;
            for d in &mut exits {
                if !matches!(d.dir, Dir::Watch(_)) {
                    charge_tree(&repeat, &mut left)?;
                    analysis_control::admit_path(&repeat, &mut self.control)?;
                    d.prefix.insert(0, repeat.clone());
                }
            }
        }
        if !open {
            self.memo[si] = Some(Ok(analysis_control::deps(&exits, &mut self.control)?));
        }
        Ok(exits)
    }

    fn compute(&mut self, si: ShapeId) -> Result<Vec<Dep>, Fallback> {
        let shapes = self.shapes;
        let shape = &shapes.shapes[si];
        self.expr_steps = 0;
        let mut out: Vec<Dep> = Vec::new();
        if shape.deactivated {
            // a deactivated shape conforms without reading anything
            return Ok(out);
        }
        // the value nodes are reached over the path
        let mut path = Vec::new();
        if let Some(p) = &shape.path {
            path.push(analysis_control::nnf(p, false, &mut self.control)?);
        }
        for p in &path {
            for (prefix, pred, dir) in analysis_control::steps(p, &mut self.control)? {
                out.push(Dep {
                    prefix,
                    pred: Some(pred),
                    dir,
                });
            }
        }
        // the value nodes may include the nodes `sh:values` and `sh:defaultValue` compute;
        // `None`: some of them are not reached from the focus node
        let mut anchored_values = true;
        let mut value_prefix = analysis_control::prefix(&path, &mut self.control)?;
        if let Some(e) = shape.deactivated_expr {
            self.expr_deps(e, &Some(Vec::new()), &None, &mut out)?;
        }
        if shape.values.is_some() || shape.default_value.is_some() {
            let mut reaches = vec![Some(analysis_control::prefix(&path, &mut self.control)?)];
            for e in [shape.values, shape.default_value].into_iter().flatten() {
                let value_path = Some(analysis_control::prefix(&path, &mut self.control)?);
                reaches.push(self.expr_deps(e, &Some(Vec::new()), &value_path, &mut out)?);
            }
            match alt(reaches) {
                Some(p) => value_prefix = p,
                None => anchored_values = false,
            }
        }
        let path_for_values = value_prefix;
        // where an expression finds the variable `value`: the value nodes, when each is
        // reached over the path
        let value_pre: Pre = if anchored_values {
            Some(analysis_control::prefix(
                &path_for_values,
                &mut self.control,
            )?)
        } else {
            None
        };
        // only `sh:class` and `sh:closed` read the graph at the value nodes, and both
        // check `anchored_values` first
        let at_values = |pred: Option<NamedNode>, control: &mut _| {
            Ok::<_, Fallback>(Dep {
                prefix: analysis_control::prefix(&path_for_values, control)?,
                pred,
                dir: Dir::Out,
            })
        };
        let mut nested: Vec<ShapeId> = Vec::new();
        // shapes evaluated at the members of the value nodes (`sh:memberShape`)
        let mut members: Vec<ShapeId> = Vec::new();
        // a list constraint reads `rdf:first` and `rdf:rest` along each value node's list
        let along_lists = |control: &mut _| {
            let mut prefix = analysis_control::prefix(&path_for_values, control)?;
            prefix.push(PropertyPath::ZeroOrMore(Box::new(PropertyPath::Predicate(
                rdf::REST.into_owned(),
            ))));
            Ok::<_, Fallback>(prefix)
        };
        let mut lists = false;
        for c in &shape.constraints {
            self.check()?;
            match c {
                Constraint::Class(_) => {
                    if !anchored_values {
                        return Err(Fallback::Sparql);
                    }
                    self.uses_classes = true;
                    out.push(at_values(Some(rdf::TYPE.into_owned()), &mut self.control)?);
                }
                Constraint::Equals(p)
                | Constraint::Disjoint(p)
                | Constraint::LessThan(p)
                | Constraint::LessThanOrEquals(p) => {
                    if let Some(p) = self.pred(*p)? {
                        out.push(Dep {
                            prefix: Vec::new(),
                            pred: Some(p),
                            dir: Dir::Out,
                        });
                    }
                }
                Constraint::Closed { .. } => {
                    if !anchored_values {
                        return Err(Fallback::Sparql);
                    }
                    out.push(at_values(None, &mut self.control)?);
                }
                Constraint::Expression(e) => {
                    self.expr_deps(*e, &Some(Vec::new()), &value_pre, &mut out)?;
                }
                // the shapes an expression computes are known only for a constant
                Constraint::NodeByExpression(e) => match &self.shapes.exprs[*e] {
                    Expr::Const(t) => {
                        if let Some(&s) = self.shapes.by_node.get(self.shapes.term(*t)) {
                            nested.push(s);
                        }
                    }
                    _ => return Err(Fallback::Sparql),
                },
                Constraint::Not(s) | Constraint::Node(s) | Constraint::Property(s) => {
                    nested.push(*s)
                }
                Constraint::And(ss) | Constraint::Or(ss) | Constraint::Xone(ss) => {
                    nested.extend(ss)
                }
                Constraint::QualifiedMin(q) | Constraint::QualifiedMax(q) => {
                    nested.push(q.shape);
                    nested.extend(&q.siblings);
                }
                // a query anchored at the focus node reads its neighbourhood
                Constraint::Sparql(c) => {
                    out.extend(self.query_reads(&c.parsed, &[("this", Vec::new())])?);
                }
                Constraint::Component(c) => {
                    let mut anchors = vec![("this", Vec::new())];
                    if c.ask {
                        // `$value` is each value node, which a computed one is not
                        // reached over the path
                        if !anchored_values {
                            return Err(Fallback::Sparql);
                        }
                        anchors.push((
                            "value",
                            analysis_control::prefix(&path_for_values, &mut self.control)?,
                        ));
                    }
                    out.extend(self.query_reads(&c.parsed, &anchors)?);
                }
                Constraint::MemberShape(s) => {
                    lists = true;
                    members.push(*s);
                }
                Constraint::MinListLength(_)
                | Constraint::MaxListLength(_)
                | Constraint::UniqueMembers(_) => lists = true,
                // these depend on the value nodes alone
                Constraint::Datatype(_)
                | Constraint::NodeKind(_)
                | Constraint::MinCount(_)
                | Constraint::MaxCount(_)
                | Constraint::MinExclusive(..)
                | Constraint::MinInclusive(..)
                | Constraint::MaxExclusive(..)
                | Constraint::MaxInclusive(..)
                | Constraint::MinLength(_)
                | Constraint::MaxLength(_)
                | Constraint::Pattern(_)
                | Constraint::LanguageIn(_)
                | Constraint::UniqueLang
                | Constraint::HasValue(_)
                | Constraint::In(_) => {}
            }
        }
        if lists {
            // the lists hang off each value node
            if !anchored_values {
                return Err(Fallback::Sparql);
            }
            for p in [rdf::FIRST, rdf::REST] {
                out.push(Dep {
                    prefix: along_lists(&mut self.control)?,
                    pred: Some(p.into_owned()),
                    dir: Dir::Out,
                });
            }
        }
        // a member shape is evaluated at each member of each value node
        for s in members {
            for d in self.deps(s)? {
                if !anchored_values {
                    return Err(Fallback::Sparql);
                }
                let mut prefix = along_lists(&mut self.control)?;
                prefix.push(PropertyPath::Predicate(rdf::FIRST.into_owned()));
                prefix.extend(d.prefix);
                out.push(Dep { prefix, ..d });
            }
            if out.len() > MAX_DEPS {
                return Err(Fallback::Budget);
            }
        }
        // a referenced shape is evaluated at each value node
        for s in nested {
            for d in self.deps(s)? {
                if !anchored_values {
                    return Err(Fallback::Sparql);
                }
                let mut prefix = analysis_control::prefix(&path_for_values, &mut self.control)?;
                prefix.extend(d.prefix);
                out.push(Dep { prefix, ..d });
            }
            if out.len() > MAX_DEPS {
                return Err(Fallback::Budget);
            }
        }
        if self.control.is_none() {
            let mut seen = FxHashSet::default();
            out.retain(|d| seen.insert(d.clone()));
            return Ok(out);
        }
        let mut seen = FxHashSet::default();
        let mut unique = Vec::new();
        for d in out {
            let copy = analysis_control::deps(std::slice::from_ref(&d), &mut self.control)?
                .pop()
                .unwrap();
            if seen.insert(copy) {
                unique.push(d);
            }
        }
        let out = unique;
        Ok(out)
    }
}

/// A prefix from the focus node to the nodes a part of a shape reaches; `None`: the
/// nodes are constants or computed, not reached from the focus node.
type Pre = Option<Vec<PropertyPath>>;

/// The union of several reaches (`None` when one of them is not anchored).
fn alt(rs: Vec<Pre>) -> Pre {
    let mut seqs: Vec<Vec<PropertyPath>> = Vec::new();
    for r in rs {
        let r = r?;
        if !seqs.contains(&r) {
            seqs.push(r);
        }
    }
    match seqs.len() {
        0 => None,
        1 => seqs.pop(),
        _ => Some(vec![PropertyPath::Alternative(
            seqs.into_iter().map(PropertyPath::Sequence).collect(),
        )]),
    }
}

impl Analyzer<'_, '_> {
    /// The reads of the node expression `e`, evaluated at the focus node that the prefix
    /// `base` reaches from the shape's focus node (`None`: an unanchored node), and the
    /// prefix that reaches its output nodes. `value` is the prefix of the nodes the
    /// variable `value` holds. An expression that reads the graph at an unanchored node,
    /// or finds nodes by what they are (instances, nodes matching a shape), is not
    /// localized.
    fn expr_deps(
        &mut self,
        e: ExprId,
        base: &Pre,
        value: &Pre,
        out: &mut Vec<Dep>,
    ) -> Result<Pre, Fallback> {
        self.check()?;
        let shapes = self.shapes;
        self.expr_steps += 1;
        if self.expr_steps > MAX_EXPR_STEPS {
            return Err(Fallback::Budget);
        }
        if out.len() > MAX_DEPS {
            // repeated reads of one path are one dependency
            if self.control.is_none() {
                let mut seen = FxHashSet::default();
                out.retain(|d| seen.insert(d.clone()));
            } else {
                let mut seen = FxHashSet::default();
                let mut unique = Vec::new();
                for d in out.drain(..) {
                    let copy = analysis_control::deps(std::slice::from_ref(&d), &mut self.control)?
                        .pop()
                        .unwrap();
                    if seen.insert(copy) {
                        unique.push(d);
                    }
                }
                *out = unique;
            }
            if out.len() > MAX_DEPS {
                return Err(Fallback::Budget);
            }
        }
        let anchored =
            |at: &Pre, control: &mut _| analysis_control::pre(at, control)?.ok_or(Fallback::Sparql);
        match &shapes.exprs[e] {
            Expr::Const(_) | Expr::Empty | Expr::List(_) => Ok(None),
            Expr::Var(n) => Ok(match n.as_str() {
                "focusNode" => analysis_control::pre(base, &mut self.control)?,
                "value" => analysis_control::pre(value, &mut self.control)?,
                _ => None,
            }),
            Expr::PathValues { path, focus } => {
                let start = match focus {
                    None => analysis_control::pre(base, &mut self.control)?,
                    Some(f) => self.expr_deps(*f, base, value, out)?,
                };
                let start = anchored(&start, &mut self.control)?;
                let p = analysis_control::nnf(path, false, &mut self.control)?;
                for (prefix, pred, dir) in analysis_control::steps(&p, &mut self.control)? {
                    let mut full = analysis_control::prefix(&start, &mut self.control)?;
                    full.extend(prefix);
                    out.push(Dep {
                        prefix: full,
                        pred: Some(pred),
                        dir,
                    });
                }
                let mut reach = start;
                reach.push(p);
                Ok(Some(reach))
            }
            Expr::Exists(x) | Expr::Count(x) | Expr::Min(x) | Expr::Max(x) | Expr::Sum(x) => {
                self.expr_deps(*x, base, value, out)?;
                Ok(None)
            }
            Expr::Distinct(x) | Expr::Limit { nodes: x, .. } | Expr::Offset { nodes: x, .. } => {
                self.expr_deps(*x, base, value, out)
            }
            Expr::If { cond, then, els } => {
                self.expr_deps(*cond, base, value, out)?;
                let mut rs = Vec::new();
                for b in [then, els].into_iter().flatten() {
                    rs.push(self.expr_deps(*b, base, value, out)?);
                }
                Ok(alt(rs))
            }
            Expr::Intersection(xs) | Expr::Concat(xs) => {
                let mut rs = Vec::new();
                for x in xs {
                    rs.push(self.expr_deps(*x, base, value, out)?);
                }
                Ok(alt(rs))
            }
            Expr::Remove { nodes, remove } => {
                self.expr_deps(*remove, base, value, out)?;
                self.expr_deps(*nodes, base, value, out)
            }
            Expr::FilterShape { nodes, shape } => {
                let r = self.expr_deps(*nodes, base, value, out)?;
                self.shape_at(*shape, &r, out)?;
                Ok(r)
            }
            Expr::OrderBy { nodes, by, .. } => {
                let r = self.expr_deps(*nodes, base, value, out)?;
                self.expr_deps(*by, &r, value, out)?;
                Ok(r)
            }
            Expr::FlatMap { nodes, map } => {
                let r = match nodes {
                    Some(n) => self.expr_deps(*n, base, value, out)?,
                    None => analysis_control::pre(base, &mut self.control)?,
                };
                self.expr_deps(*map, &r, value, out)
            }
            Expr::FindFirst { nodes, shape } | Expr::MatchAll { nodes, shape } => {
                let r = match nodes {
                    Some(n) => self.expr_deps(*n, base, value, out)?,
                    None => analysis_control::pre(base, &mut self.control)?,
                };
                self.shape_at(*shape, &r, out)?;
                Ok(if matches!(shapes.exprs[e], Expr::FindFirst { .. }) {
                    r
                } else {
                    None
                })
            }
            Expr::ConformsToShape { node, shape } => {
                let r = self.expr_deps(*node, base, value, out)?;
                match &shapes.exprs[*shape] {
                    Expr::Const(t) => {
                        if let Some(&s) = shapes.by_node.get(shapes.term(*t)) {
                            self.shape_at(s, &r, out)?;
                        }
                        Ok(None)
                    }
                    _ => Err(Fallback::Sparql),
                }
            }
            Expr::SparqlFn { args, .. } => {
                for a in args {
                    self.expr_deps(*a, base, value, out)?;
                }
                Ok(None)
            }
            Expr::Select(q) | Expr::SparqlExpr(q) => {
                let at = anchored(base, &mut self.control)?;
                out.extend(self.query_reads(&q.query, &[("this", at)])?);
                Ok(None)
            }
            Expr::InstancesOf(_)
            | Expr::NodesMatching(_)
            | Expr::Custom { .. }
            | Expr::Arg(_)
            | Expr::SparqlCall { .. } => Err(Fallback::Sparql),
        }
    }

    /// The reads of shape `si` evaluated at the nodes `at` reaches.
    fn shape_at(&mut self, si: ShapeId, at: &Pre, out: &mut Vec<Dep>) -> Result<(), Fallback> {
        let deps = self.deps(si)?;
        if deps.is_empty() {
            return Ok(());
        }
        let at = analysis_control::pre(at, &mut self.control)?.ok_or(Fallback::Sparql)?;
        for d in deps {
            let mut prefix = analysis_control::prefix(&at, &mut self.control)?;
            prefix.extend(d.prefix);
            out.push(Dep { prefix, ..d });
        }
        Ok(())
    }
}

/// Push inverses down to the predicates (`^(a/b)` is `^b/^a`).
pub(crate) fn nnf(p: &PropertyPath, inv: bool) -> PropertyPath {
    use PropertyPath as P;
    let b = |x: &PropertyPath| Box::new(nnf(x, inv));
    match p {
        P::Predicate(n) if inv => P::Inverse(Box::new(P::Predicate(n.clone()))),
        P::Predicate(n) => P::Predicate(n.clone()),
        P::Inverse(x) => nnf(x, !inv),
        P::Sequence(xs) => {
            let mut v: Vec<PropertyPath> = xs.iter().map(|x| nnf(x, inv)).collect();
            if inv {
                v.reverse();
            }
            P::Sequence(v)
        }
        P::Alternative(xs) => P::Alternative(xs.iter().map(|x| nnf(x, inv)).collect()),
        P::ZeroOrMore(x) => P::ZeroOrMore(b(x)),
        P::OneOrMore(x) => P::OneOrMore(b(x)),
        P::ZeroOrOne(x) => P::ZeroOrOne(b(x)),
    }
}

/// The edges evaluating a path (in negation normal form) reads: `(prefix, p, dir)` for
/// each predicate step, where `prefix` reaches the node whose `p` edges it follows.
pub(crate) fn steps(p: &PropertyPath) -> Vec<(Vec<PropertyPath>, NamedNode, Dir)> {
    use PropertyPath as P;
    match p {
        P::Predicate(n) => vec![(Vec::new(), n.clone(), Dir::Out)],
        P::Inverse(x) => match x.as_ref() {
            P::Predicate(n) => vec![(Vec::new(), n.clone(), Dir::In)],
            // not in negation normal form
            other => steps(&nnf(other, true)),
        },
        P::Sequence(xs) => {
            let mut out = Vec::new();
            for (i, x) in xs.iter().enumerate() {
                for (pre, n, d) in steps(x) {
                    let mut prefix = xs[..i].to_vec();
                    prefix.extend(pre);
                    out.push((prefix, n, d));
                }
            }
            out
        }
        P::Alternative(xs) => xs.iter().flat_map(steps).collect(),
        // a closure follows its steps at every node it reaches, the start included
        P::ZeroOrMore(x) | P::OneOrMore(x) => steps(x)
            .into_iter()
            .map(|(pre, n, d)| {
                let mut prefix = vec![P::ZeroOrMore(x.clone())];
                prefix.extend(pre);
                (prefix, n, d)
            })
            .collect(),
        P::ZeroOrOne(x) => steps(x),
    }
}

type AffectedShapes = std::collections::BTreeMap<ShapeId, Option<Vec<Id>>>;

impl Model {
    /// Analyze the shapes with targets.
    pub fn new(shapes: &Shapes) -> Model {
        Self::new_controlled(shapes, None)
    }

    fn new_controlled(
        shapes: &Shapes,
        mut control: Option<&mut dyn FnMut() -> Result<(), Fallback>>,
    ) -> Model {
        let n = shapes.shapes.len();
        let controlled = control.is_some();
        if let Some(check) = &mut control {
            for _ in 0..n.saturating_mul(3) {
                if check().is_err() {
                    return Model::default();
                }
            }
        }
        let mut a = Analyzer {
            shapes,
            control,
            memo: vec![None; n],
            on_stack: vec![false; n],
            watches: Vec::new(),
            depth: 0,
            expansions: 0,
            uses_classes: false,
            expr_steps: 0,
        };
        let mut plans = vec![None; n];
        let mut dynamic = FxHashSet::default();
        let mut watched: FxHashMap<_, Vec<_>> = FxHashMap::default();
        // per shape: its class targets, when they are its only read of `rdf:type` at the
        // focus node
        let mut class_only: Vec<Option<Vec<NamedNode>>> = vec![None; n];
        let mut reads: Option<FxHashSet<NamedNode>> = Some(FxHashSet::default());
        for (si, shape) in shapes.shapes.iter().enumerate() {
            if a.check().is_err() {
                plans[si] = Some(Plan::Global(Fallback::Budget));
                continue;
            }
            if shape.targets.is_empty() || shape.deactivated {
                continue;
            }
            let plan = match a.deps(si) {
                Ok(mut deps) => {
                    // the targets read the focus node's own edges
                    let mut global = None;
                    // the classes of the class targets (`None` once one is not an IRI).
                    // Only the dispatch index reads them, which an analysis under
                    // admission control does not build, so it copies no class IRI.
                    let mut classes: Option<Vec<NamedNode>> = (!controlled).then(Vec::new);
                    for t in &shape.targets {
                        if let Err(f) = a.check() {
                            global = Some(f);
                            break;
                        }
                        let (pred, dir) = match *t {
                            Target::Node(_) => continue,
                            // a target expression that reads the data graph is not
                            // localized; one that computes constants reads nothing
                            Target::Expr(e) => {
                                a.expr_steps = 0;
                                if let Err(f) = a.expr_deps(e, &None, &None, &mut Vec::new()) {
                                    if controlled {
                                        dynamic.insert(si);
                                        continue;
                                    }
                                    global = Some(f);
                                    break;
                                }
                                continue;
                            }
                            // membership reads what conformance to the shape reads, and
                            // being a node of the data graph reads every edge of the node
                            Target::Where(w) => {
                                match a.deps(w) {
                                    Ok(d) => deps.extend(d),
                                    Err(_) if controlled => {
                                        dynamic.insert(si);
                                        continue;
                                    }
                                    Err(f) => {
                                        global = Some(f);
                                        break;
                                    }
                                }
                                if matches!(
                                    shapes.candidates(w),
                                    Candidates::All | Candidates::Terms(_)
                                ) {
                                    for dir in [Dir::Out, Dir::In] {
                                        deps.push(Dep {
                                            prefix: Vec::new(),
                                            pred: None,
                                            dir,
                                        });
                                    }
                                }
                                continue;
                            }
                            Target::Class(c) => {
                                a.uses_classes = true;
                                match (shapes.term(c), &mut classes) {
                                    (Term::NamedNode(c), Some(cs)) => cs.push(c.clone()),
                                    _ => classes = None,
                                }
                                (Some(rdf::TYPE.into_owned()), Dir::Out)
                            }
                            Target::SubjectsOf(p) | Target::ObjectsOf(p) => {
                                let pred = match a.pred(p) {
                                    Ok(p) => p,
                                    Err(f) => {
                                        global = Some(f);
                                        break;
                                    }
                                };
                                (
                                    pred,
                                    if matches!(t, Target::SubjectsOf(_)) {
                                        Dir::Out
                                    } else {
                                        Dir::In
                                    },
                                )
                            }
                        };
                        // a target predicate that is not an IRI selects nothing
                        if let Some(pred) = pred {
                            deps.push(Dep {
                                prefix: Vec::new(),
                                pred: Some(pred),
                                dir,
                            });
                        }
                    }
                    match global {
                        Some(f) => {
                            reads = None;
                            Plan::Global(f)
                        }
                        None => {
                            let admission = (|| {
                                for d in &deps {
                                    analysis_control::admit_prefix(&d.prefix, &mut a.control)?;
                                    analysis_control::admit_prefix(&d.prefix, &mut a.control)?;
                                    a.check()?;
                                    if let Some(p) = &d.pred {
                                        analysis_control::admit_iri(p, &mut a.control)?;
                                    }
                                }
                                Ok::<_, Fallback>(())
                            })();
                            match admission {
                                Ok(()) => {
                                    // each class target adds one read of `rdf:type` at the
                                    // focus node: are they all of them?
                                    let focus_types = deps
                                        .iter()
                                        .filter(|d| {
                                            d.prefix.is_empty()
                                                && d.dir == Dir::Out
                                                && d.pred
                                                    .as_ref()
                                                    .is_some_and(|p| p.as_ref() == rdf::TYPE)
                                        })
                                        .count();
                                    class_only[si] = classes
                                        .filter(|cs| !cs.is_empty() && cs.len() == focus_types);
                                    deps.retain(|d| {
                                        if let Dir::Watch(i) = d.dir {
                                            watched
                                                .entry(a.watches[i].predicate.clone())
                                                .or_default()
                                                .push((si, i));
                                            if let Some(set) = &mut reads {
                                                set.insert(a.watches[i].predicate.clone());
                                            }
                                            false
                                        } else {
                                            true
                                        }
                                    });
                                    Plan::Local(group(deps, &mut reads))
                                }
                                Err(f) => Plan::Global(f),
                            }
                        }
                    }
                }
                Err(f) => {
                    reads = None;
                    Plan::Global(f)
                }
            };
            plans[si] = Some(plan);
        }
        if a.uses_classes
            && let Some(r) = &mut reads
        {
            r.insert(rdfs::SUB_CLASS_OF.into_owned());
        }
        let dispatch = (!controlled).then(|| Dispatch::new(&plans, &class_only));
        Model {
            globals: plans
                .iter()
                .enumerate()
                .filter_map(|(si, p)| match p {
                    Some(Plan::Global(f)) => Some((si, *f)),
                    _ => None,
                })
                .collect(),
            dynamic,
            plans,
            reads,
            uses_classes: a.uses_classes,
            dispatch,
            watched,
            watches: a.watches,
        }
    }

    /// The shapes validated in full whatever the write, and why.
    pub fn global(&self) -> impl Iterator<Item = (ShapeId, Fallback)> + '_ {
        self.globals.iter().copied()
    }

    /// Whether shape `si` is validated on its own (it has targets and is active).
    pub fn validated(&self, si: ShapeId) -> bool {
        self.plans.get(si).is_some_and(Option::is_some)
    }

    /// Some localized shape reads classes: a change to `rdfs:subClassOf` then affects
    /// the instances of the classes whose subclasses it changes.
    pub fn uses_classes(&self) -> bool {
        self.uses_classes
    }

    pub(crate) fn reads_predicate(&self, view: &Snapshot, p: Id) -> sparkles_core::Result<bool> {
        let Some(Term::NamedNode(name)) = view.term(p) else {
            return Err(sparkles_core::Error::invalid(
                "invalid SHACL change predicate",
            ));
        };
        Ok(self
            .reads
            .as_ref()
            .is_none_or(|reads| reads.contains(&name)))
    }

    /// Whether a change with one of these predicates can change a validation.
    pub fn reads_any(&self, view: &Snapshot, preds: &FxHashSet<Id>) -> bool {
        match &self.reads {
            None => true,
            // decode the few changed predicates rather than look up every one read
            Some(r) if preds.len() < r.len() => preds
                .iter()
                .any(|&id| matches!(view.term(id), Some(Term::NamedNode(n)) if r.contains(&n))),
            Some(r) => r.iter().any(|p| {
                view.lookup_iri(p.as_str())
                    .is_some_and(|id| preds.contains(&id))
            }),
        }
    }

    /// The focus nodes each localized shape must be validated on after the changed
    /// triples `changes` (`(s, p, o)`, ids of `view`): those whose result can differ
    /// between `base` and `view`. `None` for the shapes validated in full and those not
    /// validated on their own. Ids are those of `view`.
    ///
    /// The changed nodes are bucketed once by predicate and side (and changed class),
    /// and each shape reads its groups' buckets in turn, so the focus budget stops a
    /// write as soon as one shape passes it, before the nodes of later shapes are
    /// gathered.
    #[cfg(test)]
    pub(crate) fn affected(
        &self,
        view: &Snapshot,
        states: [Option<&DataGraph>; 2],
        changes: &[[Id; 3]],
        tuning: &Tuning,
        last_focus: &[Option<usize>],
        opts: Option<&crate::ValidateOptions>,
    ) -> anyhow::Result<Result<Vec<Option<Vec<Id>>>, Fallback>> {
        Ok(self
            .affected_sparse(view, states, changes, tuning, last_focus, opts)?
            .map(|mut sparse| {
                self.plans
                    .iter()
                    .enumerate()
                    .map(|(si, plan)| {
                        sparse
                            .remove(&si)
                            .unwrap_or_else(|| matches!(plan, Some(Plan::Local(_))).then(Vec::new))
                    })
                    .collect()
            }))
    }

    /// Only reached shapes occur in this map. A missing entry needs no
    /// evaluation. A present entry with no nodes requests the whole shape.
    pub(crate) fn affected_sparse(
        &self,
        view: &Snapshot,
        states: [Option<&DataGraph>; 2],
        changes: &[[Id; 3]],
        tuning: &Tuning,
        last_focus: &[Option<usize>],
        opts: Option<&crate::ValidateOptions>,
    ) -> anyhow::Result<Result<AffectedShapes, Fallback>> {
        let defaults = crate::ValidateOptions::default();
        let controls = opts.unwrap_or(&defaults);
        let check = || bounded::check_controls(controls, controls.deadline);
        let mut work = bounded::Work::reverse(controls, tuning.max_visit);
        check()?;
        let d = self.dispatch.as_ref();
        let changed = match Changed::new(view, changes, d, states, tuning.max_visit, opts)? {
            Ok(c) => c,
            Err(f) => return Ok(Err(f)),
        };
        // the groups to visit: those the index reaches, or every group
        let reached: Box<dyn Iterator<Item = GroupRef>> = match d {
            Some(d) => Box::new(changed.reached(d, &check)?.into_iter()),
            None => Box::new(self.plans.iter().enumerate().flat_map(|(si, p)| {
                let n = match p {
                    Some(Plan::Local(groups)) => groups.len(),
                    _ => 0,
                };
                (0..n).map(move |gi| (si, gi))
            })),
        };
        let mut visited = 0usize;
        let mut total = 0usize;
        let mut cache: FxHashMap<&[PropertyPath], CPath> = FxHashMap::default();
        let mut out = AffectedShapes::new();
        // A disconnected pattern can change the result for every target, but
        // only when the delta matches it. Resolve constants in the post vocabulary
        // (it includes deleted terms), without scanning either data graph.
        if !self.watched.is_empty() {
            for &[s, p, o] in changes {
                check()?;
                let Some(Term::NamedNode(name)) = view.term(p) else {
                    return Err(
                        sparkles_core::Error::invalid("invalid SHACL change predicate").into(),
                    );
                };
                let Some(indices) = self.watched.get(&name) else {
                    continue;
                };
                for &(si, index) in indices {
                    check()?;
                    if visited >= tuning.max_visit {
                        return Ok(Err(Fallback::Budget));
                    }
                    visited += 1;
                    if matches!(out.get(&si), Some(None)) {
                        continue;
                    }
                    let watch = &self.watches[index];
                    let matches = |node: &Option<NamedNode>, id| -> sparkles_core::Result<bool> {
                        let Some(n) = node else { return Ok(true) };
                        Ok(view
                            .lookup_iri_controlled(n.as_str(), &mut |_| Ok(()), &mut || Ok(()))?
                            == Some(id))
                    };
                    if matches(&watch.subject, s)? && matches(&watch.object, o)? {
                        out.insert(si, None);
                    }
                }
            }
        }
        let mut reached = reached.peekable();
        while let Some(&(si, _)) = reached.peek() {
            let Some(Plan::Local(groups)) = &self.plans[si] else {
                reached.next();
                continue;
            };
            if matches!(out.get(&si), Some(None)) {
                reached.next();
                continue;
            }
            let classes = d.and_then(|d| d.shape_classes[si].as_deref());
            let share_limit = last_focus
                .get(si)
                .copied()
                .flatten()
                .map(|n| (n as f64 * tuning.max_share) as usize);
            // whether `n` focus nodes of this shape pass the budget: both limits grow
            // with `n`, so the first node past them decides
            let over = |n: usize| {
                total + n > tuning.max_focus
                    || (n > tuning.share_floor && share_limit.is_some_and(|l| n > l))
            };
            let mut nodes: FxHashSet<Id> = FxHashSet::default();
            let mut admit = |id| {
                if nodes.contains(&id) {
                    return true;
                }
                if over(nodes.len() + 1) {
                    return false;
                }
                nodes.insert(id);
                true
            };
            while let Some((_, gi)) = reached.next_if(|&(s, _)| s == si) {
                check()?;
                let g = &groups[gi];
                let classes = if g.prefix.is_empty() { classes } else { None };
                let mut first = true;
                let mut seen: FxHashSet<Id> = FxHashSet::default();
                let rev = if g.prefix.is_empty() {
                    None
                } else {
                    if !cache.contains_key(g.prefix.as_slice()) {
                        let mut seq = Vec::new();
                        for path in &g.prefix {
                            check()?;
                            seq.push(CPath::compile_checked(
                                path,
                                &mut |n| view.lookup_iri(n.as_str()).unwrap_or(Id::UNDEF),
                                &check,
                            )?);
                        }
                        cache.insert(&g.prefix, CPath::Inverse(Box::new(CPath::Seq(seq))));
                    }
                    Some(&cache[g.prefix.as_slice()])
                };
                let done = changed.each_node(g, classes, &check, &mut |x| {
                    check()?;
                    if first {
                        first = false;
                        #[cfg(test)]
                        observe_group();
                    }
                    #[cfg(test)]
                    observe_node();
                    let Some(rev) = rev else {
                        return Ok(admit(x));
                    };
                    if !seen.insert(x) {
                        return Ok(true);
                    }
                    for data in states.iter().flatten() {
                        // both budgets are enforced while the reverse path is walked: a
                        // node with many readers stops it as soon as the visits are spent,
                        // or at the first focus node past the focus budget, before the
                        // rest of its readers are read
                        let left = tuning.max_visit.saturating_sub(visited);
                        let Some(n) = rev.stream_bounded(data, x, left, &mut work, &mut admit)?
                        else {
                            return Ok(false);
                        };
                        visited += n;
                    }
                    Ok(true)
                })?;
                if !done {
                    return Ok(Err(Fallback::Budget));
                }
            }
            total += nodes.len();
            let mut ordered = Vec::with_capacity(nodes.len());
            for node in nodes {
                check()?;
                ordered.push(node);
            }
            sparkles_budget::sort_checked(&mut ordered, check)?;
            if !ordered.is_empty() {
                out.insert(si, Some(ordered));
            }
        }
        Ok(Ok(out))
    }
}

/// Outcome of looking up the superclasses of one changed `rdf:type` class.
enum SuperScan {
    /// Complete transitive closure of superclasses within the per-class and write-wide limits.
    Found(FxHashSet<Id>),
    /// This class alone exceeded `max`, so its subjects route to the shared overflow bucket.
    Overflow,
    /// The write-wide raw-row scan budget ran out, triggering `Fallback::Budget`.
    Budget,
}

/// Look up `class` and its transitive `rdfs:subClassOf` superclasses across `states`.
///
/// The scan streams raw index rows before graph filtering and deduplication so every row
/// read counts against `scan_budget` and polls the caller controls. A class whose distinct
/// superclass closure exceeds `max` returns `SuperScan::Overflow`, and exhausting
/// `scan_budget` across the write returns `SuperScan::Budget`.
fn superclasses(
    states: [Option<&DataGraph>; 2],
    class: Id,
    max: usize,
    scan_budget: &mut usize,
    opts: Option<&crate::ValidateOptions>,
) -> anyhow::Result<SuperScan> {
    let mut all = FxHashSet::default();
    all.insert(class);
    let defaults = crate::ValidateOptions::default();
    let check =
        || bounded::check_controls(opts.unwrap_or(&defaults), opts.and_then(|o| o.deadline));
    for data in states.iter().flatten() {
        let mut seen = FxHashSet::default();
        seen.insert(class);
        let mut stack = vec![class];
        while let Some(c) = stack.pop() {
            check()?;
            let mut over = false;
            let completed =
                data.stream_objects_budgeted(c, data.sub_class_of, scan_budget, check, |sup| {
                    if seen.insert(sup) {
                        all.insert(sup);
                        stack.push(sup);
                        if all.len() > max {
                            over = true;
                            return false;
                        }
                    }
                    true
                })?;
            if !completed {
                return Ok(SuperScan::Budget);
            }
            if over {
                return Ok(SuperScan::Overflow);
            }
        }
    }
    Ok(SuperScan::Found(all))
}

#[cfg(test)]
thread_local! {
    static GROUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn observe_group() {
    GROUPS.with(|g| g.set(g.get() + 1));
}

/// The groups [`Model::affected`] has visited on this thread since the last call.
#[cfg(test)]
pub(crate) fn take_groups_visited() -> usize {
    GROUPS.with(|g| g.replace(0))
}

#[cfg(test)]
thread_local! {
    static NODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn observe_node() {
    NODES.with(|g| g.set(g.get() + 1));
}

/// The changed nodes [`Model::affected`] has read from its buckets on this thread
/// since the last call.
#[cfg(test)]
pub(crate) fn take_nodes_read() -> usize {
    NODES.with(|g| g.replace(0))
}

/// Group dependencies by prefix, and add their predicates to `reads`.
fn group(deps: Vec<Dep>, reads: &mut Option<FxHashSet<NamedNode>>) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut index: FxHashMap<Vec<PropertyPath>, usize> = FxHashMap::default();
    for d in deps {
        let i = *index.entry(d.prefix.clone()).or_insert_with(|| {
            groups.push(Group {
                prefix: d.prefix.clone(),
                out: Preds::default(),
                inn: Preds::default(),
            });
            groups.len() - 1
        });
        let g = &mut groups[i];
        let preds = match d.dir {
            Dir::Out => &mut g.out,
            Dir::In => &mut g.inn,
            Dir::Watch(_) | Dir::Cycle(_) => unreachable!("unresolved read in local dispatch"),
        };
        match d.pred {
            None => {
                preds.any = true;
                *reads = None;
            }
            Some(p) => {
                if let Some(r) = reads {
                    r.insert(p.clone());
                }
                if !preds.set.contains(&p) {
                    preds.set.push(p);
                }
            }
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RdfFormat;

    fn model(ttl: &str) -> (Shapes, Model) {
        let s = Shapes::parse(
            &format!(
                "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> . {ttl}"
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let m = Model::new(&s);
        (s, m)
    }

    fn plan_of<'m>(s: &Shapes, m: &'m Model, iri: &str) -> &'m Plan {
        let node = Term::NamedNode(NamedNode::new(iri).unwrap());
        let si = s.shapes.iter().position(|x| x.node == node).unwrap();
        m.plans[si].as_ref().unwrap()
    }

    #[test]
    fn selected_and_sparse_inverse_sequences_follow_the_full_report() {
        use crate::validate::{Compilation, Sel, validate, validate_selected, validate_sparse};
        use sparkles_core::{sparql::update::update, store::Store};
        let (shapes, _) = model(
            "ex:S a sh:PropertyShape ; sh:targetNode ex:z ;
             sh:path [ sh:inversePath ( ex:p ex:q ) ] ; sh:minCount 1 .
             ex:T a sh:PropertyShape ; sh:targetNode ex:a ; sh:path ex:p ; sh:minCount 1 .",
        );
        let store = Store::in_memory(Default::default());
        let opts = Default::default();
        let compiled = Compilation::default();
        let index = shapes
            .shapes
            .iter()
            .position(|s| s.node.to_string() == "<http://ex.org/S>")
            .unwrap();
        for (edit, failures) in [
            (
                "INSERT DATA { ex:a ex:p ex:b, ex:c . ex:z ex:other ex:a }",
                1,
            ),
            ("INSERT DATA { ex:b ex:q ex:z . ex:c ex:q ex:z }", 0),
            ("DELETE DATA { ex:c ex:q ex:z }", 0),
            ("DELETE DATA { ex:b ex:q ex:z }", 1),
            ("INSERT DATA { ex:d ex:unrelated ex:z }", 1),
        ] {
            update(
                &store,
                &format!("PREFIX ex: <http://ex.org/> {edit}"),
                &Default::default(),
            )
            .unwrap();
            let snap = store.snapshot();
            let full = validate(&snap, &shapes, &opts).unwrap();
            assert_eq!(full.results.len(), failures, "{edit}");
            let node = snap.lookup_iri("http://ex.org/z").unwrap();
            let (mut data, ids) = DataGraph::new(snap, None, &[], &[], &shapes).unwrap();
            let mut selection = vec![Sel::Skip; shapes.len()];
            selection[index] = Sel::Nodes(vec![node, node]);
            let selected = validate_selected(
                &mut data,
                &ids,
                &shapes,
                &opts,
                &selection,
                None,
                Some(&compiled),
            )
            .unwrap();
            let sparse = validate_sparse(
                &mut data,
                &ids,
                &shapes,
                &opts,
                vec![(index, Sel::Admitted(vec![node]))],
                None,
                &compiled,
            )
            .unwrap();
            for run in [&selected[index], &sparse[0]] {
                assert_eq!(run.focus, 1);
                assert_eq!(run.results, full.results, "{edit}");
            }
        }
    }

    #[test]
    fn reads_of_paths_and_references() {
        let (s, m) = model(
            "ex:S a sh:NodeShape ; sh:targetClass ex:C ;
               sh:property [ sh:path ( ex:a [ sh:inversePath ex:b ] ) ; sh:class ex:D ] ;
               sh:property [ sh:path [ sh:zeroOrMorePath ex:c ] ; sh:node ex:T ] .
             ex:T a sh:NodeShape ; sh:property [ sh:path ex:d ; sh:minCount 1 ] .",
        );
        let reads: Vec<String> = {
            let mut v: Vec<String> = m
                .reads
                .as_ref()
                .unwrap()
                .iter()
                .map(|n| n.as_str().rsplit(['/', '#']).next().unwrap().to_string())
                .collect();
            v.sort();
            v
        };
        assert_eq!(reads, ["a", "b", "c", "d", "subClassOf", "type"]);
        assert!(m.uses_classes());
        let Plan::Local(groups) = plan_of(&s, &m, "http://ex.org/S") else {
            panic!("local")
        };
        let prefixes: FxHashSet<String> = groups
            .iter()
            .map(|g| {
                g.prefix
                    .iter()
                    .map(|p| p.to_sparql())
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .collect();
        // ε (a, c, rdf:type of the target), a (^b), a/^b (rdf:type of sh:class),
        // c* (c, d of ex:T at each value)
        for p in [
            "",
            "<http://ex.org/a>",
            "<http://ex.org/a>/(^<http://ex.org/b>)",
            "<http://ex.org/c>*",
        ] {
            assert!(prefixes.contains(p), "{p} in {prefixes:?}");
        }
    }

    #[test]
    fn sparql_recursion_and_closed_shapes() {
        let (s, m) = model(
            "ex:R a sh:NodeShape ; sh:targetNode ex:x ; sh:property [ sh:path ex:p ; sh:node ex:R ] .
             ex:Q a sh:NodeShape ; sh:targetNode ex:y ;
               sh:sparql [ sh:select \"SELECT $this WHERE { ?x <http://ex.org/p> ?y }\" ] .
             ex:L a sh:NodeShape ; sh:targetNode ex:y ;
               sh:sparql [ sh:select \"SELECT $this WHERE { $this <http://ex.org/k> ?k . ?o <http://ex.org/k> ?k }\" ] .
             ex:W a sh:NodeShape ;
               sh:targetWhere [ sh:property [ sh:path ex:age ; sh:minCount 1 ] ] .
             ex:Z a sh:NodeShape ; sh:targetNode ex:z ; sh:closed true .",
        );
        // an anchored query reads ex:k at the focus node and at its ex:k values
        let Plan::Local(groups) = plan_of(&s, &m, "http://ex.org/L") else {
            panic!("local")
        };
        assert_eq!(groups.len(), 2, "{groups:?}");
        // a where target reads what the where shape reads
        let Plan::Local(groups) = plan_of(&s, &m, "http://ex.org/W") else {
            panic!("local")
        };
        assert_eq!(groups[0].out.set.len(), 1, "{groups:?}");
        assert!(matches!(plan_of(&s, &m, "http://ex.org/R"), Plan::Local(_)));
        assert!(matches!(plan_of(&s, &m, "http://ex.org/Q"), Plan::Local(_)));
        assert!(matches!(plan_of(&s, &m, "http://ex.org/Z"), Plan::Local(_)));
        assert!(m.reads.is_none());
    }

    /// Each target expression below takes about 65,000 steps to walk, and the two of them
    /// together take more than the budget of one analysis. The budget is per expression, so
    /// the shape stays localized.
    #[test]
    fn each_target_expression_has_its_own_step_budget() {
        let mut ttl = String::from("@prefix shnex: <http://www.w3.org/ns/shacl-node-expr#> .\n");
        ttl.push_str("_:e1 shnex:concat ( ex:k ex:k ) .\n");
        for i in 2..=15 {
            ttl.push_str(&format!(
                "_:e{i} shnex:concat ( _:e{} _:e{} ) .\n",
                i - 1,
                i - 1
            ));
        }
        ttl.push_str(
            "ex:S a sh:NodeShape ; sh:property [ sh:path ex:p ; sh:minCount 1 ] ;
               sh:targetNode [ shnex:concat ( _:e15 ) ] ,
                             [ shnex:concat ( _:e15 ex:z ) ] .",
        );
        let (s, m) = model(&ttl);
        assert!(
            matches!(plan_of(&s, &m, "http://ex.org/S"), Plan::Local(_)),
            "{:?}",
            plan_of(&s, &m, "http://ex.org/S")
        );
    }

    /// The ids of `iris` (under `http://ex.org/` unless absolute) in `snap`.
    fn ids(snap: &Snapshot, iris: [&str; 3]) -> [Id; 3] {
        iris.map(|i| {
            let iri = if i.contains(':') {
                i.to_string()
            } else {
                format!("http://ex.org/{i}")
            };
            snap.lookup_iri(&iri).unwrap()
        })
    }

    /// One changed predicate among 10,000 disjoint local shapes visits one group, and
    /// finds what checking every group finds; one changed type visits only the class
    /// targets of the class and its superclasses.
    #[test]
    fn dispatch_visits_only_the_groups_a_change_reaches() {
        use sparkles_core::sparql::{QueryOptions, update::update};
        use sparkles_core::store::{Store, StoreOptions};
        let n = 10_000;
        let mut ttl = String::new();
        for i in 0..n {
            ttl.push_str(&format!(
                "ex:S{i} a sh:NodeShape ; sh:targetClass ex:C{i} ;
                   sh:property [ sh:path ex:p{i} ; sh:minCount 1 ] .\n"
            ));
        }
        // a shape whose own constraint reads rdf:type at the focus node: every type
        // change reaches it
        ttl.push_str(
            "ex:K a sh:NodeShape ; sh:targetClass ex:K ; sh:class ex:K .
             ex:R a sh:NodeShape ; sh:targetSubjectsOf ex:r ;
               sh:property [ sh:path ex:r ; sh:node ex:T ] .
             ex:T a sh:NodeShape ; sh:property [ sh:path ex:p5 ; sh:maxCount 1 ] .",
        );
        let (s, m) = model(&ttl);
        let local = m
            .plans
            .iter()
            .filter(|p| matches!(p, Some(Plan::Local(_))))
            .count();
        assert_eq!(local, n + 2);
        let mut scan = m.clone();
        scan.dispatch = None;
        let store = Store::in_memory(StoreOptions::default());
        update(
            &store,
            "PREFIX ex: <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA { ex:n5 a ex:C5 ; ex:p5 ex:v . ex:m ex:r ex:n5 . ex:n3 a ex:C3 , ex:D ; ex:unread ex:D .
               ex:D rdfs:subClassOf ex:C9 }",
            &QueryOptions::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let (data, _) = DataGraph::new(snap.clone(), None, &[], &[], &s).unwrap();
        let tuning = Tuning::default();
        let run = |m: &Model, change: [Id; 3]| {
            take_groups_visited();
            let a = m
                .affected(&snap, [Some(&data), None], &[change], &tuning, &[], None)
                .unwrap()
                .unwrap();
            (a, take_groups_visited())
        };
        let shape = |iri: &str| {
            let node = Term::NamedNode(NamedNode::new(iri).unwrap());
            s.shapes.iter().position(|x| x.node == node).unwrap()
        };
        // one predicate: the shape that reads it at the focus node, and the shape that
        // reads it one step away (ex:R over ex:r)
        let change = ids(&snap, ["n5", "p5", "v"]);
        let (a, visited) = run(&m, change);
        assert_eq!(visited, 2);
        let (b, all) = run(&scan, change);
        assert!(all >= 2);
        assert_eq!(a, b);
        assert_eq!(a[shape("http://ex.org/S5")], Some(vec![change[0]]));
        assert_eq!(
            a[shape("http://ex.org/R")],
            Some(vec![ids(&snap, ["m", "r", "n5"])[0]])
        );
        // one type: ex:D is below ex:C9 (and itself), so S9's class target and ex:K's
        // own rdf:type read; S3, which n3 is also a target of, is not reached
        let change = ids(
            &snap,
            ["n3", "http://www.w3.org/1999/02/22-rdf-syntax-ns#type", "D"],
        );
        let (a, visited) = run(&m, change);
        assert_eq!(visited, 2);
        let n3 = Some(vec![change[0]]);
        assert_eq!(a[shape("http://ex.org/S9")], n3);
        assert_eq!(a[shape("http://ex.org/K")], n3);
        assert_eq!(a[shape("http://ex.org/S3")], Some(vec![]));
        let (b, all) = run(&scan, change);
        assert_eq!(all, n + 1);
        // the scan reaches a superset, which validates to the same results
        for (x, y) in a.iter().zip(&b) {
            let (x, y) = (x.as_deref().unwrap_or(&[]), y.as_deref().unwrap_or(&[]));
            assert!(x.iter().all(|i| y.contains(i)));
        }
        // the predicate skip decodes the changed predicates only
        let preds: FxHashSet<Id> = [change[1]].into_iter().collect();
        assert!(m.reads_any(&snap, &preds));
        let unread: FxHashSet<Id> = [ids(&snap, ["n3", "unread", "D"])[1]].into_iter().collect();
        assert!(!m.reads_any(&snap, &unread));
        assert!(!scan.reads_any(&snap, &unread));
    }

    /// 2,000 shapes that all target one class and read one predicate at the focus
    /// node, and a write of 2,000 such triples: the class table holds each group once,
    /// and the focus budget stops the write inside the first shape, after reading one
    /// node past it, rather than after pairing every shape with every changed node.
    #[test]
    fn the_focus_budget_stops_before_the_cross_product() {
        use sparkles_core::sparql::{QueryOptions, update::update};
        use sparkles_core::store::{Store, StoreOptions};
        let n = 2000;
        let mut ttl = String::new();
        for i in 0..n {
            ttl.push_str(&format!(
                "ex:S{i} a sh:NodeShape ; sh:targetClass ex:C , ex:C ;
                   sh:property [ sh:path ex:p ; sh:minCount 1 ] .\n"
            ));
        }
        let (s, m) = model(&ttl);
        let d = m.dispatch.as_ref().unwrap();
        assert_eq!(d.class_groups.len(), 1);
        assert_eq!(d.class_groups[0].len(), n);
        assert!(d.shape_classes.iter().flatten().all(|cs| cs == &[0]));
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::from("PREFIX ex: <http://ex.org/> INSERT DATA {");
        for j in 0..n {
            data.push_str(&format!(" ex:n{j} a ex:C ; ex:p ex:v ."));
        }
        data.push_str(" }");
        update(&store, &data, &QueryOptions::default()).unwrap();
        let snap = store.snapshot();
        let (graph, _) = DataGraph::new(snap.clone(), None, &[], &[], &s).unwrap();
        let p = ids(&snap, ["n0", "p", "v"])[1];
        let ty = ids(
            &snap,
            ["n0", "http://www.w3.org/1999/02/22-rdf-syntax-ns#type", "C"],
        );
        let preds: Vec<[Id; 3]> = (0..n)
            .map(|j| ids(&snap, [format!("n{j}").as_str(), "p", "v"]))
            .collect();
        let types: Vec<[Id; 3]> = preds.iter().map(|c| [c[0], ty[1], ty[2]]).collect();
        assert!(preds.iter().all(|c| c[1] == p));
        let tight = Tuning {
            max_focus: 100,
            ..Tuning::default()
        };
        for (m, changes) in [(&m, &preds), (&m, &types)] {
            let mut scan = m.clone();
            scan.dispatch = None;
            for m in [m, &scan] {
                take_nodes_read();
                take_groups_visited();
                let r = m
                    .affected(&snap, [Some(&graph), None], changes, &tight, &[], None)
                    .unwrap();
                assert_eq!(r, Err(Fallback::Budget));
                assert_eq!(take_nodes_read(), tight.max_focus + 1);
                assert_eq!(take_groups_visited(), 1);
                // the share of a shape's focus nodes stops it the same way
                let share = Tuning {
                    share_floor: 10,
                    ..Tuning::default()
                };
                let last = vec![Some(n); m.plans.len()];
                let r = m
                    .affected(&snap, [Some(&graph), None], changes, &share, &last, None)
                    .unwrap();
                assert_eq!(r, Err(Fallback::Budget));
                let limit = (n as f64 * share.max_share) as usize;
                assert_eq!(take_nodes_read(), limit + 1);
            }
        }
    }

    #[test]
    fn dependency_fix_class_credit_uses_sorted_ids() {
        use sparkles_core::store::Store;
        let mut shapes = String::new();
        let store = Store::in_memory(Default::default());
        let mut tx = store.write();
        let ty = tx.intern(&Term::NamedNode(rdf::TYPE.into_owned())).unwrap();
        let mut changes = Vec::new();
        for i in 0..24 {
            shapes.push_str(&format!(
                "ex:S{i} a sh:NodeShape ; sh:targetClass ex:C{i} .\n"
            ));
            let mut intern = |n: &str| {
                tx.intern(&Term::NamedNode(
                    NamedNode::new(format!("http://ex.org/{n}{i}")).unwrap(),
                ))
                .unwrap()
            };
            let change = [intern("n"), ty, intern("C")];
            tx.insert([change[0], ty, change[2], Id::DEFAULT_GRAPH])
                .unwrap();
            changes.push(change);
        }
        tx.commit().unwrap();
        let (_, m) = model(&shapes);
        let snap = store.snapshot();
        changes.sort_unstable_by_key(|r| r[2]);
        let expected = changes[0][2];
        for _ in 0..24 {
            changes.rotate_left(1);
            let routed = Changed::new(&snap, &changes, m.dispatch.as_ref(), [None, None], 1, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                routed
                    .class_types
                    .values()
                    .flatten()
                    .copied()
                    .collect::<Vec<_>>(),
                vec![expected]
            );
        }
    }

    /// A class with more direct superclasses than the visit limit: the scan of its
    /// superclasses stops at the first one past the limit, and the type change reaches
    /// every class target.
    #[test]
    fn superclass_scans_stop_at_the_visit_limit() {
        use sparkles_core::sparql::{QueryOptions, update::update};
        use sparkles_core::store::{Store, StoreOptions};
        let (s, m) = model(
            "ex:A a sh:NodeShape ; sh:targetClass ex:Top ;
               sh:property [ sh:path ex:p ; sh:minCount 1 ] .
             ex:B a sh:NodeShape ; sh:targetClass ex:Other ;
               sh:property [ sh:path ex:q ; sh:minCount 1 ] .",
        );
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::from(
            "PREFIX ex: <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA { ex:x a ex:Wide . ex:Wide rdfs:subClassOf ex:Top .",
        );
        for j in 0..1000 {
            data.push_str(&format!(" ex:Wide rdfs:subClassOf ex:Sup{j} ."));
        }
        data.push_str(" }");
        update(&store, &data, &QueryOptions::default()).unwrap();
        let snap = store.snapshot();
        let (graph, _) = DataGraph::new(snap.clone(), None, &[], &[], &s).unwrap();
        let change = ids(
            &snap,
            [
                "x",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "Wide",
            ],
        );
        let wide = change[2];
        let small = Tuning {
            max_visit: 10,
            ..Tuning::default()
        };
        crate::data::take_rows_streamed();
        let mut budget = small.max_visit * 8;
        assert!(matches!(
            superclasses(
                [Some(&graph), None],
                wide,
                small.max_visit,
                &mut budget,
                None
            )
            .unwrap(),
            SuperScan::Overflow
        ));
        // the class and its first ten superclasses pass the limit of ten classes: the
        // scan stops at its tenth row, not after its 1,001
        assert_eq!(crate::data::take_rows_streamed(), small.max_visit);
        let mut big_budget = 20_000;
        let SuperScan::Found(all) =
            superclasses([Some(&graph), None], wide, 2000, &mut big_budget, None).unwrap()
        else {
            panic!("expected full superclass closure within budget");
        };
        assert_eq!(all.len(), 1002);
        // past the limit the change reaches both class targets, conservatively
        let a = m
            .affected(&snap, [Some(&graph), None], &[change], &small, &[], None)
            .unwrap()
            .unwrap();
        let shape = |iri: &str| {
            let node = Term::NamedNode(NamedNode::new(iri).unwrap());
            s.shapes.iter().position(|x| x.node == node).unwrap()
        };
        assert_eq!(a[shape("http://ex.org/A")], Some(vec![change[0]]));
        assert_eq!(a[shape("http://ex.org/B")], Some(vec![change[0]]));
        // within it, only the class target above ex:Wide
        let a = m
            .affected(
                &snap,
                [Some(&graph), None],
                &[change],
                &Tuning::default(),
                &[],
                None,
            )
            .unwrap()
            .unwrap();
        assert_eq!(a[shape("http://ex.org/A")], Some(vec![change[0]]));
        assert_eq!(a[shape("http://ex.org/B")], Some(vec![]));
    }

    /// Many class targets, one changed type with too many superclasses to look up, and
    /// many unrelated changed types: only the overflowing type's subject reaches every
    /// class target, once per shape, and the types that were looked up still reach
    /// their own targets alone.
    #[test]
    fn superclass_overflow_reaches_every_target_with_its_own_subjects_only() {
        use sparkles_core::sparql::{QueryOptions, update::update};
        use sparkles_core::store::{Store, StoreOptions};
        let n = 300;
        let mut ttl = String::new();
        for i in 0..n {
            ttl.push_str(&format!(
                "ex:S{i} a sh:NodeShape ; sh:targetClass ex:C{i} ;
                   sh:property [ sh:path ex:p{i} ; sh:minCount 1 ] .\n"
            ));
        }
        let (s, m) = model(&ttl);
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::from(
            "PREFIX ex: <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA { ex:x a ex:Wide, ex:Wide2 . ex:y a ex:Sub . ex:Sub rdfs:subClassOf ex:C7 .
               ex:n3 a ex:C3 .",
        );
        for j in 0..20 {
            data.push_str(&format!(
                " ex:Wide rdfs:subClassOf ex:Sup{j} . ex:Wide2 rdfs:subClassOf ex:SupB{j} ."
            ));
        }
        for j in 0..n {
            data.push_str(&format!(" ex:u{j} a ex:U{j} ."));
        }
        data.push_str(" }");
        update(&store, &data, &QueryOptions::default()).unwrap();
        let snap = store.snapshot();
        let (graph, _) = DataGraph::new(snap.clone(), None, &[], &[], &s).unwrap();
        let ty = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        let mut changes = vec![
            ids(&snap, ["x", ty, "Wide"]),
            ids(&snap, ["y", ty, "Sub"]),
            ids(&snap, ["n3", ty, "C3"]),
            ids(&snap, ["x", ty, "Wide2"]),
        ];
        for j in 0..n {
            changes.push(ids(
                &snap,
                [format!("u{j}").as_str(), ty, format!("U{j}").as_str()],
            ));
        }
        let [x, y, n3] = [changes[0][0], changes[1][0], changes[2][0]];
        let shape = |i: usize| {
            let node = Term::NamedNode(NamedNode::new(format!("http://ex.org/S{i}")).unwrap());
            s.shapes.iter().position(|x| x.node == node).unwrap()
        };
        let small = Tuning {
            max_visit: 10,
            ..Tuning::default()
        };
        take_nodes_read();
        take_groups_visited();
        let a = m
            .affected(&snap, [Some(&graph), None], &changes, &small, &[], None)
            .unwrap()
            .unwrap();
        // one read of x per class target, and one of each looked-up subject: not every
        // changed type for every shape
        assert_eq!(take_groups_visited(), n);
        assert_eq!(take_nodes_read(), n + 2);
        for i in 0..n {
            let mut want = vec![x];
            match i {
                3 => want.push(n3),
                7 => want.push(y),
                _ => {}
            }
            want.sort_unstable();
            assert_eq!(a[shape(i)], Some(want), "S{i}");
        }
        // within the limit ex:Wide reaches no target, and the result above is the
        // precise one with x added to every class target
        let precise = m
            .affected(
                &snap,
                [Some(&graph), None],
                &changes,
                &Tuning::default(),
                &[],
                None,
            )
            .unwrap()
            .unwrap();
        for i in 0..n {
            let want = match i {
                3 => vec![n3],
                7 => vec![y],
                _ => vec![],
            };
            assert_eq!(precise[shape(i)], Some(want), "S{i}");
        }
        // and both are within what checking every group against every change finds,
        // which pairs every shape with every changed type and so needs a focus budget
        // past the default one
        let mut scan = m.clone();
        scan.dispatch = None;
        let unbounded = Tuning {
            max_focus: usize::MAX,
            ..small
        };
        take_nodes_read();
        let all = scan
            .affected(&snap, [Some(&graph), None], &changes, &unbounded, &[], None)
            .unwrap()
            .unwrap();
        assert!(take_nodes_read() >= n * (n + 3));
        for (x, y) in a.iter().zip(&all) {
            let (x, y) = (x.as_deref().unwrap_or(&[]), y.as_deref().unwrap_or(&[]));
            assert!(x.iter().all(|i| y.contains(i)));
        }
    }

    /// The changed predicates no group reads, or reads on one side only, get no bucket
    /// for the side no group reads.
    #[test]
    fn unread_predicates_get_no_buckets() {
        use sparkles_core::sparql::{QueryOptions, update::update};
        use sparkles_core::store::{Store, StoreOptions};
        let (_s, m) = model(
            "ex:S a sh:NodeShape ; sh:targetNode ex:a ;
               sh:property [ sh:path ex:p ; sh:minCount 1 ] ;
               sh:property [ sh:path [ sh:inversePath ex:b ] ; sh:minCount 1 ] .",
        );
        let store = Store::in_memory(StoreOptions::default());
        update(
            &store,
            "PREFIX ex: <http://ex.org/>
             INSERT DATA { ex:a ex:p ex:v ; ex:unread ex:v ; ex:q ex:z . ex:v ex:b ex:a }",
            &QueryOptions::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let changes = [
            ids(&snap, ["a", "p", "v"]),
            ids(&snap, ["v", "b", "a"]),
            ids(&snap, ["a", "unread", "v"]),
            ids(&snap, ["a", "q", "z"]),
        ];
        let keys = |m: &FxHashMap<NamedNode, Vec<Id>>| {
            let mut k: Vec<String> = m.keys().map(|n| n.as_str().to_string()).collect();
            k.sort();
            k
        };
        let d = m.dispatch.as_ref().unwrap();
        let c = Changed::new(&snap, &changes, Some(d), [None, None], 100, None)
            .unwrap()
            .unwrap();
        assert_eq!(keys(&c.subjects), ["http://ex.org/p"]);
        assert_eq!(keys(&c.objects), ["http://ex.org/b"]);
        assert!(c.types.is_empty() && c.class_types.is_empty() && c.overflow.is_empty());
        // without a dispatch index every group is visited, so every bucket is kept
        let c = Changed::new(&snap, &changes, None, [None, None], 100, None)
            .unwrap()
            .unwrap();
        assert_eq!(c.subjects.len(), 4);
        assert_eq!(c.objects.len(), 4);
    }

    /// A changed hub with 5,000 reverse readers and a focus budget of ten: the reverse
    /// walk stops at the eleventh reader, inside the index scan, rather than reading
    /// every reader the visit limit allows before the focus budget is checked.
    #[test]
    fn the_focus_budget_stops_reverse_walks_inside_the_scan() {
        use sparkles_core::sparql::{QueryOptions, update::update};
        use sparkles_core::store::{Store, StoreOptions};
        let (s, m) = model(
            "ex:S a sh:NodeShape ; sh:targetSubjectsOf ex:link ;
               sh:property [ sh:path ( ex:link ex:value ) ; sh:maxCount 1 ] .",
        );
        let n = 5000;
        let store = Store::in_memory(StoreOptions::default());
        let mut data =
            String::from("PREFIX ex: <http://ex.org/> INSERT DATA { ex:hub ex:value ex:v .");
        for i in 0..n {
            data.push_str(&format!(" ex:s{i} ex:link ex:hub ."));
        }
        data.push_str(" }");
        update(&store, &data, &QueryOptions::default()).unwrap();
        let snap = store.snapshot();
        let (graph, _) = DataGraph::new(snap.clone(), None, &[], &[], &s).unwrap();
        let change = ids(&snap, ["hub", "value", "v"]);
        let tight = Tuning {
            max_focus: 10,
            max_visit: n,
            ..Tuning::default()
        };
        crate::data::take_rows_streamed();
        let r = m
            .affected(&snap, [Some(&graph), None], &[change], &tight, &[], None)
            .unwrap();
        assert_eq!(r, Err(Fallback::Budget));
        assert_eq!(crate::data::take_rows_streamed(), tight.max_focus + 1);
        // with room for every reader, the walk reads each once and finds them all
        let wide = Tuning {
            max_visit: n,
            ..Tuning::default()
        };
        let a = m
            .affected(&snap, [Some(&graph), None], &[change], &wide, &[], None)
            .unwrap()
            .unwrap();
        assert_eq!(crate::data::take_rows_streamed(), n);
        let node = Term::NamedNode(NamedNode::new("http://ex.org/S").unwrap());
        let si = s.shapes.iter().position(|x| x.node == node).unwrap();
        assert_eq!(a[si].as_ref().map(Vec::len), Some(n));
    }

    /// An analysis under admission control builds no dispatch index, so it copies no
    /// class IRI for one.
    #[test]
    fn controlled_analysis_keeps_no_class_table() {
        let s = Shapes::parse(
            "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
             ex:S a sh:NodeShape ; sh:targetClass ex:C ;
               sh:property [ sh:path ex:p ; sh:minCount 1 ] .",
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let mut ok = || Ok::<(), Fallback>(());
        let m = Model::new_controlled(&s, Some(&mut ok));
        assert!(m.dispatch.is_none());
        assert!(
            m.plans
                .iter()
                .flatten()
                .all(|p| matches!(p, Plan::Local(_)))
        );
        assert!(Model::new(&s).dispatch.is_some());
    }

    #[test]
    fn inverse_of_a_sequence() {
        let p = PropertyPath::Inverse(Box::new(PropertyPath::Sequence(vec![
            PropertyPath::Predicate(NamedNode::new("http://ex.org/a").unwrap()),
            PropertyPath::Predicate(NamedNode::new("http://ex.org/b").unwrap()),
        ])));
        assert_eq!(
            nnf(&p, false).to_sparql(),
            "(^<http://ex.org/b>)/(^<http://ex.org/a>)"
        );
        let st = steps(&nnf(&p, false));
        assert_eq!(st.len(), 2);
        assert_eq!((st[0].0.len(), st[0].2), (0, Dir::In));
        assert_eq!((st[1].0.len(), st[1].2), (1, Dir::In));
    }

    /// Many changed types descending from a wide parent hit the write-wide superclass
    /// scan budget and return `Fallback::Budget` instead of scanning O(types × max_visit).
    #[test]
    fn write_wide_superclass_scan_budget_triggers_fallback() {
        use sparkles_core::sparql::{QueryOptions, update::update};
        use sparkles_core::store::{Store, StoreOptions};
        let (s, m) = model(
            "ex:S a sh:NodeShape ; sh:targetClass ex:C ;
               sh:property [ sh:path ex:p ; sh:minCount 1 ] .",
        );
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::from(
            "PREFIX ex: <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA {",
        );
        for j in 0..20 {
            data.push_str(&format!(" ex:Parent rdfs:subClassOf ex:Sup{j} ."));
        }
        for i in 0..30 {
            data.push_str(&format!(
                " ex:Child{i} rdfs:subClassOf ex:Parent . ex:x{i} a ex:Child{i} ."
            ));
        }
        data.push_str(" }");
        update(&store, &data, &QueryOptions::default()).unwrap();
        let snap = store.snapshot();
        let (graph, _) = DataGraph::new(snap.clone(), None, &[], &[], &s).unwrap();
        let ty = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        let changes: Vec<[Id; 3]> = (0..30)
            .map(|i| {
                ids(
                    &snap,
                    [format!("x{i}").as_str(), ty, format!("Child{i}").as_str()],
                )
            })
            .collect();
        let small = Tuning {
            max_visit: 10,
            ..Tuning::default()
        };
        crate::data::take_rows_streamed();
        let r = m
            .affected(&snap, [Some(&graph), None], &changes, &small, &[], None)
            .unwrap();
        assert_eq!(r, Err(Fallback::Budget));
        // write-wide budget is 8 * max_visit = 80 rows (plus 1 row that detects budget == 0)
        assert!(crate::data::take_rows_streamed() <= small.max_visit * 8 + 1);
    }

    /// Excluded named-graph `rdfs:subClassOf` rows are charged against the write-wide scan
    /// budget before graph filtering, so a large excluded prefix triggers `Fallback::Budget`
    /// even when it yields zero visible superclasses.
    #[test]
    fn excluded_graph_subclass_rows_count_against_scan_budget() {
        use sparkles_core::sparql::{QueryOptions, update::update};
        use sparkles_core::store::{Store, StoreOptions};
        let (s, m) = model(
            "ex:S a sh:NodeShape ; sh:targetClass ex:C ;
               sh:property [ sh:path ex:p ; sh:minCount 1 ] .",
        );
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::from(
            "PREFIX ex: <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA { ex:x a ex:Hidden . GRAPH ex:excluded {",
        );
        for j in 0..200 {
            data.push_str(&format!(" ex:Hidden rdfs:subClassOf ex:Sup{j} ."));
        }
        data.push_str(" } }");
        update(&store, &data, &QueryOptions::default()).unwrap();
        let snap = store.snapshot();
        // Default graph only: none of the 200 rows in `ex:excluded` are visible.
        let (graph, _) = DataGraph::new(snap.clone(), None, &[], &[], &s).unwrap();
        let ty = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        let change = ids(&snap, ["x", ty, "Hidden"]);
        let small = Tuning {
            max_visit: 10,
            ..Tuning::default()
        };
        crate::data::take_rows_streamed();
        let r = m
            .affected(&snap, [Some(&graph), None], &[change], &small, &[], None)
            .unwrap();
        assert_eq!(r, Err(Fallback::Budget));
        // Zero visible rows were emitted, yet the raw excluded prefix spent the 80-row budget.
        assert_eq!(crate::data::take_rows_streamed(), 0);
    }
}
