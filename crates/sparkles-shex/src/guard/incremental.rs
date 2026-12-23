//! Incremental write-time ShEx validation: which associations of the shape map a write
//! can affect.
//!
//! Validating a node against a shape reads its neighbourhood: its arcs with the
//! predicates the schema's triple constraints mention (outgoing, and incoming for
//! inverse constraints; every outgoing arc for a CLOSED shape). A triple constraint
//! whose value expression refers to a shape (a reference or an inline shape) goes on to
//! the neighbourhoods of the values, at any depth and through recursion. So the result
//! of an association can change only if a changed triple is an arc read at its node or
//! at a node its references reach. Those nodes are found by walking the referring
//! constraints backwards from the changed triples' endpoints, in the state before the
//! write and in the state after it (the first changed arc on the way from the node is
//! reached over unchanged arcs, so it is reached in both).
//!
//! That walk reaches every node that refers to a changed one, however little the write
//! changes. When the guard knows the typing of the head (every pair the validations of
//! the map discovered, with its value), it walks only where typings change: it types
//! the pairs of the nodes the write touched, reading the other pairs the head had as
//! `true` from that typing, and goes on to the nodes that refer to a pair whose value
//! changed. A pair the head had as `false` is typed again wherever it is read, because
//! a greatest fixed point can turn it `true`, unless it failed with every reference
//! unknown: only a change to its own neighbourhood can turn such a pair `true`. So a new `foaf:knows` arc between two
//! people who conform validates one node, not every person who knows them.
//!
//! Negated shape reads and EXTRA on references invalidate their potential
//! readers in both states before typing. A missing old verdict seeds the
//! reverse walk even when no selector currently reaches that node.
//!
//! A `{FOCUS p o}` or `{s p FOCUS}` selector selects a node by an arc, so a changed `p`
//! arc can add or remove an association at its subject (or object). A term selector
//! selects its node in every state. A SPARQL selector can select anything, so a map
//! with one is validated in full.

use crate::ir::{Dir, Ir, PairKind, Se, SeId};
use crate::typing::{AdmittedVec, allocation_bytes};
use crate::{Association, NodeSelector, ShapeMap};
use oxrdf::Term;
use rustc_hash::FxHashSet;
use sparkles_core::guard::WriteOptions;
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::sparql::output::{
    OutputBudget, OutputReservation, OwnedTerm, SnapshotOutputRoot, term_bytes,
};
use sparkles_core::store::{Chunk, Snapshot};
use sparkles_core::validation::DataGraph;
use std::collections::{BTreeMap, BTreeSet};

/// The static part of the analysis: what a validation reads and follows.
#[derive(Clone, Debug, Default)]
pub(super) struct Plan {
    /// arcs a validation follows from a node to a value whose neighbourhood it reads
    steps: Vec<(String, Dir)>,
    by_kind: Vec<(PairKind, String, Dir)>,
    /// predicates of the outgoing arcs read at a node (`None`: every one)
    out: Option<FxHashSet<String>>,
    /// predicates of the incoming arcs read at a node
    inn: FxHashSet<String>,
    /// Unique value pair kinds read across arcs, in schema order.
    pub reader_kinds: Vec<PairKind>,
    /// Negative shape dependencies require invalidation before reusing a verdict.
    pub negative: bool,
    /// the map has a SPARQL selector
    pub sparql: bool,
}

/// Whether a value expression reads the neighbourhood of the value.
fn refers(ir: &Ir, se: SeId, depth: usize, opts: &WriteOptions) -> sparkles_core::Result<bool> {
    opts.check()?;
    if depth > 256 {
        return Ok(true);
    }
    match &ir.ses[se.index()] {
        Se::Ref(_) | Se::Shape(_) => Ok(true),
        Se::And(xs) | Se::Or(xs) => {
            for &x in xs {
                if refers(ir, x, depth + 1, opts)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Se::Not(x) => refers(ir, *x, depth + 1, opts),
        Se::Nc(_) | Se::External => Ok(false),
    }
}

impl Plan {
    pub fn new(ir: &Ir, map: &ShapeMap, opts: &WriteOptions) -> sparkles_core::Result<Plan> {
        let mut p = Plan {
            out: Some(FxHashSet::default()),
            ..Default::default()
        };
        for se in &ir.ses {
            opts.check()?;
            if matches!(se, Se::Not(_)) {
                p.negative = true;
                break;
            }
        }
        let mut kinds = FxHashSet::default();
        let mut steps = FxHashSet::default();
        for s in &ir.shapes {
            opts.check()?;
            // EXTENDS can apply EXTRA to an inherited constraint.
            p.negative |= s.ext.is_some() && !s.extra.is_empty();
            if s.closed || s.ext.is_some() {
                p.out = None;
            }
            for tc in &s.tcs {
                opts.check()?;
                match tc.dir {
                    Dir::Out => {
                        if let Some(o) = &mut p.out {
                            o.insert(tc.pred.clone());
                        }
                    }
                    Dir::In => {
                        p.inn.insert(tc.pred.clone());
                    }
                }
                if let Some(v) = tc.value
                    && refers(ir, v, 0, opts)?
                {
                    let kind = tc.pair.expect("compiled value expression has a pair");
                    if kinds.insert(kind) {
                        p.reader_kinds.push(kind);
                    }
                    // An EXTRA arc may be left over only if its value fails.
                    if !p.negative {
                        for pred in &s.extra {
                            opts.check()?;
                            if *pred == tc.pred {
                                p.negative = true;
                                break;
                            }
                        }
                    }
                    p.by_kind.push((kind, tc.pred.clone(), tc.dir));
                    if steps.insert((tc.pred.clone(), tc.dir)) {
                        p.steps.push((tc.pred.clone(), tc.dir));
                    }
                }
            }
            if let Some(o) = &mut p.out {
                for pred in &s.extra {
                    opts.check()?;
                    o.insert(pred.clone());
                }
            }
        }
        for a in &map.0 {
            opts.check()?;
            match &a.node {
                NodeSelector::Term(_) => {}
                NodeSelector::Focus {
                    predicate,
                    focus_is_subject,
                    ..
                } => {
                    // Selector membership reads the same endpoint as a constraint.
                    // Re-probe all selectors there in both states, even on deletion.
                    if *focus_is_subject {
                        if let Some(out) = &mut p.out {
                            out.insert(predicate.as_str().into());
                        }
                    } else {
                        p.inn.insert(predicate.as_str().into());
                    }
                }
                NodeSelector::Sparql(_) => p.sparql = true,
            }
        }
        Ok(p)
    }

    /// Relevance and direct invalidation must agree on selector reads.
    /// A closed shape, EXTENDS or a query selector can read every predicate.
    pub fn reads(&self) -> Option<impl Iterator<Item = &String>> {
        if self.sparql {
            return None;
        }
        Some(self.out.as_ref()?.iter().chain(&self.inn))
    }

    /// Whether a validation follows references from a node to its values (the case
    /// where a changed arc can change the results of other nodes).
    pub fn refers(&self) -> bool {
        !self.steps.is_empty()
    }

    /// The plan's predicates as ids of `view` (predicates it does not have are left
    /// out: no arc has them).
    pub fn resolve(
        &self,
        view: &Snapshot,
        check: &dyn Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<Resolved> {
        let ids = |ps: &FxHashSet<String>| -> sparkles_core::Result<FxHashSet<Id>> {
            let mut ids = FxHashSet::default();
            for p in ps {
                check()?;
                if let Some(id) = view.lookup_iri(p) {
                    ids.insert(id);
                }
            }
            Ok(ids)
        };
        let mut steps = Vec::new();
        for (p, dir) in &self.steps {
            check()?;
            if let Some(id) = view.lookup_iri(p) {
                steps.push((id, *dir));
            }
        }
        let mut by_kind = rustc_hash::FxHashMap::<_, Vec<_>>::default();
        for (kind, p, dir) in &self.by_kind {
            check()?;
            if let Some(id) = view.lookup_iri(p) {
                let steps = by_kind.entry(*kind).or_default();
                if !steps.contains(&(id, *dir)) {
                    steps.push((id, *dir));
                }
            }
        }
        Ok(Resolved {
            by_kind,
            out: self.out.as_ref().map(ids).transpose()?,
            inn: ids(&self.inn)?,
            steps,
        })
    }
}

/// Admission for one incremental walk, kept across its propagation rounds. Node
/// admission bounds the region. Edge admission also bounds repeated reads of the
/// same node and rows outside the selected data graph.
pub(super) struct Walk<'a> {
    seen: BTreeSet<Id>,
    max_nodes: usize,
    edges_left: usize,
    /// Bound retained association indices and propagation seeds independently
    /// of scanned graph edges. Many labels can select one node.
    pairs_left: usize,
    check: &'a dyn Fn() -> sparkles_core::Result<()>,
}

impl<'a> Walk<'a> {
    pub fn new(
        max_nodes: usize,
        max_edges: usize,
        check: &'a dyn Fn() -> sparkles_core::Result<()>,
    ) -> Self {
        let pairs_left = super::MAX_DEPENDENCIES;
        #[cfg(test)]
        let pairs_left = super::tests::pair_limit(pairs_left);
        Self {
            seen: BTreeSet::new(),
            max_nodes,
            edges_left: max_edges,
            pairs_left,
            check,
        }
    }

    pub fn restart(&mut self) {
        self.seen.clear();
    }

    /// The read-only region can be shared with typing workers.
    pub fn admitted(&self) -> &BTreeSet<Id> {
        &self.seen
    }

    /// `None` refuses a new node before inserting it.
    pub fn admit(&mut self, node: Id) -> Option<bool> {
        if self.seen.contains(&node) {
            return Some(false);
        }
        if self.seen.len() == self.max_nodes {
            return None;
        }
        self.seen.insert(node);
        Some(true)
    }

    /// The changed arcs' endpoints read by constraints or selectors.
    pub fn direct(
        &mut self,
        r: &Resolved,
        changes: impl IntoIterator<Item = [Id; 4]>,
        mut accepts_graph: impl FnMut(u64) -> bool,
    ) -> sparkles_core::Result<Option<Vec<Id>>> {
        let mut out = Vec::new();
        for [s, p, o, g] in changes {
            (self.check)()?;
            if !accepts_graph(g.0) {
                continue;
            }
            let outgoing = r.out.as_ref().is_none_or(|out| out.contains(&p));
            let incoming = r.inn.contains(&p);
            let nodes = outgoing
                .then_some(s)
                .into_iter()
                .chain(incoming.then_some(o));
            for node in nodes {
                match self.admit(node) {
                    Some(true) => out.push(node),
                    Some(false) => {}
                    None => return Ok(None),
                }
            }
        }
        Ok(Some(out))
    }

    /// Start a conservative walk with the bounded direct seeds, over both states.
    pub fn affected(
        &mut self,
        r: &Resolved,
        states: [Option<&DataGraph>; 2],
        seeds: Vec<Id>,
    ) -> sparkles_core::Result<Option<Vec<Id>>> {
        for &node in &seeds {
            (self.check)()?;
            if self.admit(node).is_none() {
                return Ok(None);
            }
        }
        if !self.expand(r, states, seeds, |_| {})? {
            return Ok(None);
        }
        let mut nodes = Vec::with_capacity(self.seen.len());
        for &node in &self.seen {
            (self.check)()?;
            nodes.push(node);
        }
        Ok(Some(nodes))
    }

    pub fn take_pair(&mut self) -> bool {
        let Some(remaining) = self.pairs_left.checked_sub(1) else {
            return false;
        };
        self.pairs_left = remaining;
        true
    }

    fn take_edge(&mut self) -> bool {
        let Some(remaining) = self.edges_left.checked_sub(1) else {
            return false;
        };
        self.edges_left = remaining;
        true
    }

    /// Check FOCUS membership with an exact triple prefix or a wildcard existence scan.
    /// `None` means the incremental row allowance was exhausted.
    fn focus(
        &mut self,
        data: &DataGraph,
        node: Id,
        predicate: Id,
        other: Option<Id>,
        focus_is_subject: bool,
    ) -> sparkles_core::Result<Option<bool>> {
        let (perm, first, second) = if focus_is_subject {
            (Perm::Spo, node, predicate)
        } else {
            (Perm::Pos, predicate, node)
        };
        let prefix = [first.0, second.0, other.map_or(0, |id| id.0)];
        let len = if other.is_some() { 3 } else { 2 };
        let mut found = false;
        let complete = scan_rows(data, perm, &prefix[..len], self.check, |_, graph| {
            if !self.take_edge() {
                return false;
            }
            found = data.sel.accepts(graph);
            !found
        })?;
        Ok((complete || found).then_some(found))
    }

    /// Walk the referring constraints backwards from already admitted roots.
    /// `false` exhausts the incremental allowance. The caller's stop is an error.
    pub fn expand(
        &mut self,
        r: &Resolved,
        states: [Option<&DataGraph>; 2],
        mut stack: Vec<Id>,
        mut each_new: impl FnMut(Id),
    ) -> sparkles_core::Result<bool> {
        self.expand_from(r, states, &mut stack, &[], &mut each_new)
    }

    /// Known positive flips only narrow the first hop. A newly reached
    /// reader may change any of its same-node pairs, so continue from it
    /// with every step. Missing pairs and negative reads use full roots.
    pub fn expand_from(
        &mut self,
        r: &Resolved,
        states: [Option<&DataGraph>; 2],
        stack: &mut Vec<Id>,
        flips: &[(Id, PairKind)],
        mut each_new: impl FnMut(Id),
    ) -> sparkles_core::Result<bool> {
        let check = self.check;
        let mut flips = flips.iter();
        loop {
            let (node, steps) = if let Some(&(n, k)) = flips.next() {
                let Some(steps) = r.by_kind.get(&k) else {
                    continue;
                };
                (n, steps)
            } else if let Some(n) = stack.pop() {
                (n, &r.steps)
            } else {
                break;
            };
            check()?;
            for data in states.iter().flatten() {
                for &(predicate, dir) in steps {
                    check()?;
                    let (perm, prefix) = match dir {
                        // (reader, predicate, node): an outgoing constraint at reader
                        Dir::Out => (Perm::Pos, [predicate.0, node.0]),
                        // (node, predicate, reader): an inverse constraint at reader
                        Dir::In => (Perm::Spo, [node.0, predicate.0]),
                    };
                    if !scan_rows(data, perm, &prefix, check, |reader, graph| {
                        if !self.take_edge() {
                            return false;
                        }
                        if data.sel.accepts(graph) {
                            match self.admit(Id(reader)) {
                                Some(true) => {
                                    stack.push(Id(reader));
                                    each_new(Id(reader));
                                }
                                Some(false) => {}
                                None => return false,
                            }
                        }
                        true
                    })? {
                        return Ok(false);
                    }
                }
            }
        }
        check()?;
        Ok(true)
    }
}

/// Poll the merge, including tombstones, and each visible row before graph filtering.
fn scan_rows(
    data: &DataGraph,
    perm: Perm,
    prefix: &[u64],
    check: &dyn Fn() -> sparkles_core::Result<()>,
    mut visit: impl FnMut(u64, u64) -> bool,
) -> sparkles_core::Result<bool> {
    let mut more = true;
    let mut row = |reader, graph| {
        check()?;
        more = visit(reader, graph);
        Ok(more)
    };
    data.snap.scan_checked(perm, prefix, check, |chunk| {
        match chunk {
            Chunk::Row(k) => return row(k[2], k[3]),
            Chunk::Block(b, lo, hi) => {
                for i in lo..hi {
                    if !row(b.cols[2][i], b.cols[3][i])? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    })?;
    Ok(more)
}

/// A [`Plan`] with its predicates resolved against one state.
pub(super) struct Resolved {
    out: Option<FxHashSet<Id>>,
    inn: FxHashSet<Id>,
    steps: Vec<(Id, Dir)>,
    by_kind: rustc_hash::FxHashMap<PairKind, Vec<(Id, Dir)>>,
}

/// An incremental map owns both the association slots and their lexical copies.
/// Keep both reservations until the map has dropped, including on early returns.
pub(super) struct AdmittedMap {
    pub map: ShapeMap,
    storage: Option<OutputReservation>,
    payload: OutputReservation,
}

impl AdmittedMap {
    fn new(budget: &OutputBudget) -> sparkles_core::Result<Self> {
        Ok(Self {
            map: ShapeMap::default(),
            storage: None,
            payload: budget.reserve(0)?,
        })
    }

    fn push(
        &mut self,
        (term, label): (&Term, &crate::ShapeLabel),
        budget: &OutputBudget,
    ) -> sparkles_core::Result<()> {
        let label_bytes = match label {
            crate::ShapeLabel::Iri(s) | crate::ShapeLabel::BNode(s) => s.len() as u64,
            crate::ShapeLabel::Start => 0,
        };
        let next = term_bytes(term)
            .and_then(|n| n.checked_add(label_bytes))
            .and_then(|n| n.checked_add(self.payload.bytes()))
            .ok_or_else(|| sparkles_core::Error::invalid("ShEx association size overflow"))?;
        self.payload.grow_to(next)?;
        let rows = &mut self.map.0;
        if rows.len() == rows.capacity() {
            let capacity = rows.len().saturating_mul(2).max(4);
            let credit = budget.reserve(allocation_bytes::<Association>(capacity)?)?;
            rows.reserve_exact(capacity - rows.len());
            self.storage = Some(credit);
        }
        rows.push(Association {
            node: NodeSelector::Term(term.clone()),
            shape: label.clone(),
        });
        Ok(())
    }
}

type FocusEntry = ((bool, Id, Option<Id>), u32, bool);

/// Candidate-local selector index. The sorted (node, map index) range
/// merges with focus selectors and absent terms in original map order.
/// No speculative dictionary IDs cross a candidate boundary.
#[derive(Default)]
pub(super) struct Selectors {
    fixed: AdmittedVec<(Id, u32)>,
    other: AdmittedVec<u32>,
    focus: AdmittedVec<FocusEntry>,
    hits: AdmittedVec<u32>,
}

impl Selectors {
    fn new(
        map: &ShapeMap,
        view: &Snapshot,
        walk: &Walk<'_>,
        budget: &OutputBudget,
    ) -> sparkles_core::Result<Self> {
        let mut index = Self::default();
        // Small maps benefit from exact prefix probes even on hubs.
        let use_focus = map
            .0
            .iter()
            .filter(|a| matches!(a.node, NodeSelector::Focus { .. }))
            .take(17)
            .count()
            > 16;
        for (i, a) in map.0.iter().enumerate() {
            (walk.check)()?;
            let i = u32::try_from(i).map_err(|_| {
                sparkles_core::Error::invalid("the shape map has too many associations")
            })?;
            if let NodeSelector::Term(t) = &a.node
                && let Some(id) = view.lookup_term(t)
            {
                index.fixed.push((id, i), |n| budget.reserve(n))?;
            } else if use_focus
                && let NodeSelector::Focus {
                    subject,
                    predicate,
                    object,
                    focus_is_subject,
                } = &a.node
            {
                let Some(pred) = view.lookup_iri(predicate.as_str()) else {
                    continue;
                };
                let other = match if *focus_is_subject { object } else { subject } {
                    Some(t) => {
                        let Some(id) = view.lookup_term(t) else {
                            continue;
                        };
                        Some(id)
                    }
                    None => None,
                };
                index
                    .focus
                    .push(((*focus_is_subject, pred, other), i, false), |n| {
                        budget.reserve(n)
                    })?;
            } else {
                index.other.push(i, |n| budget.reserve(n))?;
            }
        }
        index.fixed.values.sort_unstable();
        index.focus.values.sort_unstable();
        (walk.check)()?;
        Ok(index)
    }

    /// Probe each incident direction once, testing both wildcard and
    /// fixed endpoints. Mark each selector at most once across graphs.
    fn incident(
        &mut self,
        node: Id,
        data: &DataGraph,
        walk: &mut Walk<'_>,
        budget: &OutputBudget,
    ) -> sparkles_core::Result<bool> {
        let entries = &mut self.focus.values;
        let hits = &mut self.hits;
        let check = walk.check;
        for (subject, perm) in [(true, Perm::Spo), (false, Perm::Osp)] {
            if entries.is_empty()
                || (if subject {
                    entries.last()
                } else {
                    entries.first()
                })
                .unwrap()
                .0
                .0 != subject
            {
                continue;
            }
            let mut complete = true;
            let mut visit = |k: [u64; 4]| {
                check()?;
                if !walk.take_edge() {
                    complete = false;
                    return Ok(false);
                }
                if data.sel.accepts(k[3]) {
                    let (p, other) = if subject {
                        (Id(k[1]), Id(k[2]))
                    } else {
                        (Id(k[2]), Id(k[1]))
                    };
                    for key in [(subject, p, None), (subject, p, Some(other))] {
                        let start = entries.partition_point(|x| x.0 < key);
                        for (j, x) in entries
                            .iter_mut()
                            .enumerate()
                            .skip(start)
                            .take_while(|(_, x)| x.0 == key)
                        {
                            check()?;
                            if !x.2 {
                                hits.push(j as u32, |n| budget.reserve(n))?;
                                x.2 = true;
                            }
                        }
                    }
                }
                Ok(true)
            };
            data.snap.scan_checked(perm, &[node.0], check, |chunk| {
                match chunk {
                    Chunk::Row(k) => return visit(k),
                    Chunk::Block(b, lo, hi) => {
                        for i in lo..hi {
                            if !visit(b.key(i))? {
                                return Ok(false);
                            }
                        }
                    }
                }
                Ok(true)
            })?;
            if !complete {
                return Ok(false);
            }
        }
        for j in &mut hits.values {
            let x = &mut entries[*j as usize];
            x.2 = false;
            *j = x.1;
        }
        hits.values.sort_unstable();
        Ok(true)
    }

    fn candidates(&self, node: Id) -> impl Iterator<Item = (usize, bool)> + '_ {
        let all = &self.fixed.values;
        let mut fixed = all[all.partition_point(|x| x.0 < node)..]
            .iter()
            .take_while(move |x| x.0 == node)
            .map(|x| x.1)
            .peekable();
        let mut other = self.other.values.iter().copied().peekable();
        let mut regular = std::iter::from_fn(move || match (fixed.peek(), other.peek()) {
            (Some(a), Some(b)) if b < a => other.next(),
            (Some(_), _) => fixed.next(),
            _ => other.next(),
        })
        .peekable();
        let mut hits = self.hits.values.iter().copied().peekable();
        std::iter::from_fn(move || match (regular.peek(), hits.peek()) {
            (Some(a), Some(b)) if b < a => hits.next().map(|i| (i as usize, true)),
            (Some(_), _) => regular.next().map(|i| (i as usize, false)),
            _ => hits.next().map(|i| (i as usize, true)),
        })
    }
}

/// The associations of `map` at `nodes` (ids and terms of the state after the write)
/// in the state `data` reads (`None`: no data graph).
#[cfg(test)]
fn associations<'a>(
    map: &'a ShapeMap,
    view: &Snapshot,
    data: Option<&DataGraph>,
    nodes: impl IntoIterator<Item = (Id, &'a Term)>,
    walk: &mut Walk<'_>,
    budget: &OutputBudget,
) -> sparkles_core::Result<Option<AdmittedMap>> {
    indexed_associations(map, view, data, nodes, walk, budget, &mut None)
}

/// Both sides use the candidate vocabulary. Reuse only the selector
/// index and recompute incident matches in each graph independently.
pub(super) fn indexed_associations<'a>(
    map: &'a ShapeMap,
    view: &Snapshot,
    data: Option<&DataGraph>,
    nodes: impl IntoIterator<Item = (Id, &'a Term)>,
    walk: &mut Walk<'_>,
    budget: &OutputBudget,
    index: &mut Option<Selectors>,
) -> sparkles_core::Result<Option<AdmittedMap>> {
    let mut out = AdmittedMap::new(budget)?;
    let mut seen: FxHashSet<(&Term, &crate::ShapeLabel)> = FxHashSet::default();
    let mut here = AdmittedVec::default();
    if index.is_none() {
        *index = Some(Selectors::new(map, view, walk, budget)?);
    }
    let selectors = index.as_mut().unwrap();
    for (id, term) in nodes {
        (walk.check)()?;
        here.values.clear();
        if !node_associations(
            map,
            selectors,
            view,
            data,
            (id, term),
            &mut here,
            walk,
            budget,
        )? {
            return Ok(None);
        }
        for &i in &here.values {
            (walk.check)()?;
            let pair = association(map, i, term);
            if seen.insert(pair) {
                out.push(pair, budget)?;
            }
        }
    }
    Ok(Some(out))
}

/// The pair association `i` of `map` gives at a node `term` it selects: the node as the
/// full expansion names it (a term selector's own term) and the shape.
fn association<'a>(map: &'a ShapeMap, i: u32, term: &'a Term) -> (&'a Term, &'a crate::ShapeLabel) {
    let a = &map.0[i as usize];
    match &a.node {
        NodeSelector::Term(t) => (t, &a.shape),
        _ => (term, &a.shape),
    }
}

/// The associations of `map` that select one node `id` (`term`), as their indices in
/// `map`, in map order and without two that give the same pair.
#[allow(clippy::too_many_arguments)]
fn node_associations(
    map: &ShapeMap,
    selectors: &mut Selectors,
    view: &Snapshot,
    data: Option<&DataGraph>,
    (id, term): (Id, &Term),
    out: &mut AdmittedVec<u32>,
    walk: &mut Walk<'_>,
    budget: &OutputBudget,
) -> sparkles_core::Result<bool> {
    let fixed = |t: &Option<Term>| -> Option<Option<Id>> {
        match t {
            None => Some(None),
            Some(t) => view.lookup_term(t).map(Some),
        }
    };
    let mut seen: FxHashSet<(&Term, &crate::ShapeLabel)> = FxHashSet::default();
    selectors.hits.values.clear();
    if !selectors.focus.values.is_empty()
        && let Some(data) = data
        && !selectors.incident(id, data, walk, budget)?
    {
        return Ok(false);
    }
    for (i, matched) in selectors.candidates(id) {
        let a = &map.0[i];
        (walk.check)()?;
        let selects = matched
            || match &a.node {
                NodeSelector::Term(t) => t == term || view.lookup_term(t) == Some(id),
                NodeSelector::Focus {
                    subject,
                    predicate,
                    object,
                    focus_is_subject,
                } => {
                    let (Some(data), Some(p)) = (data, view.lookup_iri(predicate.as_str())) else {
                        continue;
                    };
                    let counterpart = if *focus_is_subject { object } else { subject };
                    let Some(other) = fixed(counterpart) else {
                        continue;
                    };
                    let Some(found) = walk.focus(data, id, p, other, *focus_is_subject)? else {
                        return Ok(false);
                    };
                    found
                }
                // a map with a SPARQL selector is not validated incrementally
                NodeSelector::Sparql(_) => false,
            };
        if selects {
            let i = u32::try_from(i).map_err(|_| {
                sparkles_core::Error::invalid("the shape map has too many associations")
            })?;
            let pair = association(map, i, term);
            if !seen.contains(&pair) {
                if !walk.take_pair() {
                    return Ok(false);
                }
                seen.insert(pair);
                out.push(i, |bytes| budget.reserve(bytes))?;
            }
        }
    }
    Ok(true)
}

pub(super) fn decode(output: &SnapshotOutputRoot, id: Id) -> sparkles_core::Result<OwnedTerm> {
    output
        .term(id)?
        .ok_or_else(|| sparkles_core::Error::invalid("missing ShEx dependency term"))
}

/// A decoded region member: its term and the indices of the associations of the map
/// that select it, one for each distinct pair.
type Member = (OwnedTerm, AdmittedVec<u32>);

/// The members of a propagation region, each decoded and associated with the shape map
/// once, when it joins, and reused by every later round of typing. A member keeps the
/// indices of its associations, not copies of their terms and labels, so overlapping
/// selectors cost one index per distinct pair.
pub(super) struct Region<'a> {
    output: &'a SnapshotOutputRoot,
    /// Member id to its decoded term and post-state selector indices.
    members: BTreeMap<Id, Member>,
    selectors: Option<Selectors>,
}

impl<'a> Region<'a> {
    pub fn new(output: &'a SnapshotOutputRoot) -> Self {
        Region {
            output,
            members: BTreeMap::new(),
            selectors: None,
        }
    }

    /// Decode and associate the new members `ids` (ids of `view`), over the state `data`
    /// reads. Members already known are skipped.
    pub fn join(
        &mut self,
        map: &ShapeMap,
        view: &Snapshot,
        data: &DataGraph,
        ids: impl IntoIterator<Item = Id>,
        walk: &mut Walk<'_>,
    ) -> sparkles_core::Result<bool> {
        #[cfg(test)]
        observe_join();
        for id in ids {
            (walk.check)()?;
            if self.members.contains_key(&id) {
                continue;
            }
            #[cfg(test)]
            observe_decode();
            let term = decode(self.output, id)?;
            let mut assoc = AdmittedVec::default();
            if self.selectors.is_none() {
                self.selectors = Some(Selectors::new(map, view, walk, self.output.budget())?);
            }
            if !node_associations(
                map,
                self.selectors.as_mut().unwrap(),
                view,
                Some(data),
                (id, term.as_term()),
                &mut assoc,
                walk,
                self.output.budget(),
            )? {
                return Ok(false);
            }
            self.members.insert(id, (term, assoc));
        }
        #[cfg(test)]
        observe_cached(self.cached());
        Ok(true)
    }

    pub fn take_selectors(&mut self) -> Option<Selectors> {
        self.selectors.take()
    }

    /// The decoded members in id order.
    pub fn nodes(&self) -> impl Iterator<Item = (Id, &Term)> {
        self.members
            .iter()
            .map(|(&id, (term, _))| (id, term.as_term()))
    }

    /// The associations of `map` the members joined with, in the state they were joined
    /// in, in the order [`associations`] gives over [`Self::nodes`].
    pub fn map(&self, map: &ShapeMap, walk: &Walk<'_>) -> sparkles_core::Result<AdmittedMap> {
        let mut seen: FxHashSet<(&Term, &crate::ShapeLabel)> = FxHashSet::default();
        let mut out = AdmittedMap::new(self.output.budget())?;
        for (term, assoc) in self.members.values() {
            (walk.check)()?;
            for &i in &assoc.values {
                (walk.check)()?;
                let pair = association(map, i, term.as_term());
                if seen.insert(pair) {
                    out.push(pair, self.output.budget())?;
                }
            }
        }
        Ok(out)
    }

    /// The association indices the members keep.
    #[cfg(test)]
    pub fn cached(&self) -> usize {
        self.members.values().map(|(_, a)| a.values.len()).sum()
    }
}

#[cfg(test)]
thread_local! {
    /// (members decoded, rounds joined) on this thread
    static DECODED: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
fn observe_decode() {
    DECODED.with(|d| d.set((d.get().0 + 1, d.get().1)));
}

#[cfg(test)]
fn observe_join() {
    DECODED.with(|d| d.set((d.get().0, d.get().1 + 1)));
}

/// The region members decoded and the rounds that joined members on this thread since
/// the last call.
#[cfg(test)]
pub(super) fn take_decoded() -> (usize, usize) {
    DECODED.with(|d| d.replace((0, 0)))
}

#[cfg(test)]
thread_local! {
    /// the most association indices a region kept on this thread
    static CACHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn observe_cached(n: usize) {
    CACHED.with(|c| c.set(c.get().max(n)));
}

/// The most association indices a region kept on this thread since the last call.
#[cfg(test)]
pub(super) fn take_cached() -> usize {
    CACHED.with(|c| c.replace(0))
}

#[cfg(test)]
mod tests;
