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
//! A `{FOCUS p o}` or `{s p FOCUS}` selector selects a node by an arc, so a changed `p`
//! arc can add or remove an association at its subject (or object). A term selector
//! selects its node in every state. A SPARQL selector can select anything, so a map
//! with one is validated in full.

use crate::ir::{Dir, Ir, Se, SeId};
use crate::{Association, NodeSelector, ShapeMap};
use oxrdf::Term;
use rustc_hash::FxHashSet;
use sparkles_core::id::Id;
use sparkles_core::index::Perm;
use sparkles_core::store::{Chunk, Snapshot};
use sparkles_core::validation::DataGraph;
use std::collections::BTreeMap;

/// The static part of the analysis: what a validation reads and follows.
#[derive(Clone, Debug, Default)]
pub(super) struct Plan {
    /// arcs a validation follows from a node to a value whose neighbourhood it reads
    steps: Vec<(String, Dir)>,
    /// predicates of the outgoing arcs read at a node (`None`: every one)
    out: Option<FxHashSet<String>>,
    /// predicates of the incoming arcs read at a node
    inn: FxHashSet<String>,
    /// the predicates of `{FOCUS p o}` (`true`) and `{s p FOCUS}` (`false`) selectors
    selectors: Vec<(String, bool)>,
    /// the map has a SPARQL selector
    pub sparql: bool,
}

/// Whether a value expression reads the neighbourhood of the value.
fn refers(ir: &Ir, se: SeId, depth: usize) -> bool {
    if depth > 256 {
        return true;
    }
    match &ir.ses[se.index()] {
        Se::Ref(_) | Se::Shape(_) => true,
        Se::And(xs) | Se::Or(xs) => xs.iter().any(|x| refers(ir, *x, depth + 1)),
        Se::Not(x) => refers(ir, *x, depth + 1),
        Se::Nc(_) | Se::External => false,
    }
}

impl Plan {
    pub fn new(ir: &Ir, map: &ShapeMap) -> Plan {
        let mut p = Plan {
            out: Some(FxHashSet::default()),
            ..Default::default()
        };
        let mut steps = FxHashSet::default();
        for s in &ir.shapes {
            if s.closed || s.ext.is_some() {
                p.out = None;
            }
            for tc in &s.tcs {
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
                if tc.value.is_some_and(|v| refers(ir, v, 0))
                    && steps.insert((tc.pred.clone(), tc.dir))
                {
                    p.steps.push((tc.pred.clone(), tc.dir));
                }
            }
            if let Some(o) = &mut p.out {
                o.extend(s.extra.iter().cloned());
            }
        }
        for a in &map.0 {
            match &a.node {
                NodeSelector::Term(_) => {}
                NodeSelector::Focus {
                    predicate,
                    focus_is_subject,
                    ..
                } => p
                    .selectors
                    .push((predicate.as_str().to_string(), *focus_is_subject)),
                NodeSelector::Sparql(_) => p.sparql = true,
            }
        }
        p
    }

    /// Whether a validation follows references from a node to its values (the case
    /// where a changed arc can change the results of other nodes).
    pub fn refers(&self) -> bool {
        !self.steps.is_empty()
    }

    /// The plan's predicates as ids of `view` (predicates it does not have are left
    /// out: no arc has them).
    pub fn resolve(&self, view: &Snapshot) -> Resolved {
        let ids = |ps: &mut dyn Iterator<Item = &String>| -> FxHashSet<Id> {
            ps.filter_map(|p| view.lookup_iri(p)).collect()
        };
        Resolved {
            out: self.out.as_ref().map(|o| ids(&mut o.iter())),
            inn: ids(&mut self.inn.iter()),
            selectors: self
                .selectors
                .iter()
                .filter_map(|(p, subj)| view.lookup_iri(p).map(|id| (id, *subj)))
                .collect(),
            steps: self
                .steps
                .iter()
                .filter_map(|(p, d)| view.lookup_iri(p).map(|id| (id, *d)))
                .collect(),
        }
    }
}

/// Admission for one incremental walk, kept across its propagation rounds. Node
/// admission bounds the region. Edge admission also bounds repeated reads of the
/// same node and rows outside the selected data graph.
pub(super) struct Walk<'a> {
    seen: FxHashSet<Id>,
    max_nodes: usize,
    edges_left: usize,
    check: &'a dyn Fn() -> sparkles_core::Result<()>,
}

impl<'a> Walk<'a> {
    pub fn new(
        max_nodes: usize,
        max_edges: usize,
        check: &'a dyn Fn() -> sparkles_core::Result<()>,
    ) -> Self {
        Self {
            seen: FxHashSet::default(),
            max_nodes,
            edges_left: max_edges,
            check,
        }
    }

    /// The read-only region can be shared with typing workers.
    pub fn admitted(&self) -> &FxHashSet<Id> {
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
                .chain(incoming.then_some(o))
                .chain(
                    r.selectors.iter().filter(|(sp, _)| *sp == p).map(
                        |(_, subj)| {
                            if *subj { s } else { o }
                        },
                    ),
                );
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
        let mut nodes: Vec<_> = self.seen.iter().copied().collect();
        nodes.sort_unstable();
        Ok(Some(nodes))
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
        let check = self.check;
        while let Some(node) = stack.pop() {
            check()?;
            for data in states.iter().flatten() {
                for &(predicate, dir) in &r.steps {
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
    selectors: Vec<(Id, bool)>,
    steps: Vec<(Id, Dir)>,
}

/// The associations of `map` at `nodes` (ids and terms of the state after the write)
/// in the state `data` reads (`None`: no data graph).
pub(super) fn associations(
    map: &ShapeMap,
    view: &Snapshot,
    data: Option<&DataGraph>,
    nodes: &[(Id, Term)],
    walk: &mut Walk<'_>,
) -> sparkles_core::Result<Option<ShapeMap>> {
    let mut out = Vec::new();
    // borrowed pairs: a pair is cloned once, however many selectors select it
    let mut seen: FxHashSet<(&Term, &crate::ShapeLabel)> = FxHashSet::default();
    let mut here = Vec::new();
    for (id, term) in nodes {
        here.clear();
        if !node_associations(map, view, data, *id, term, &mut here, walk)? {
            return Ok(None);
        }
        for &i in &here {
            let pair = association(map, i, term);
            if seen.insert(pair) {
                out.push(Association {
                    node: NodeSelector::Term(pair.0.clone()),
                    shape: pair.1.clone(),
                });
            }
        }
    }
    Ok(Some(ShapeMap(out)))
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
fn node_associations(
    map: &ShapeMap,
    view: &Snapshot,
    data: Option<&DataGraph>,
    id: Id,
    term: &Term,
    out: &mut Vec<u32>,
    walk: &mut Walk<'_>,
) -> sparkles_core::Result<bool> {
    let fixed = |t: &Option<Term>| -> Option<Option<Id>> {
        match t {
            None => Some(None),
            Some(t) => view.lookup_term(t).map(Some),
        }
    };
    let mut seen: FxHashSet<(&Term, &crate::ShapeLabel)> = FxHashSet::default();
    for (i, a) in map.0.iter().enumerate() {
        (walk.check)()?;
        let selects = match &a.node {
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
            if seen.insert(association(map, i, term)) {
                out.push(i);
            }
        }
    }
    Ok(true)
}

/// A decoded region member: its term and the indices of the associations of the map
/// that select it, one for each distinct pair.
type Member = (Term, Vec<u32>);

/// The members of a propagation region, each decoded and associated with the shape map
/// once, when it joins, and reused by every later round of typing. A member keeps the
/// indices of its associations, not copies of their terms and labels, so overlapping
/// selectors cost one index per distinct pair.
pub(super) struct Region {
    /// member id → its term and its associations in the state after the write (`None`:
    /// an id without a term, which is left out)
    members: BTreeMap<Id, Option<Member>>,
}

impl Region {
    pub fn new() -> Region {
        Region {
            members: BTreeMap::new(),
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
            let member = match view.term(id) {
                Some(term) => {
                    let mut assoc = Vec::new();
                    if !node_associations(map, view, Some(data), id, &term, &mut assoc, walk)? {
                        return Ok(false);
                    }
                    Some((term, assoc))
                }
                None => None,
            };
            self.members.insert(id, member);
        }
        #[cfg(test)]
        observe_cached(self.cached());
        Ok(true)
    }

    /// The decoded members in id order.
    pub fn nodes(&self) -> Vec<(Id, Term)> {
        self.members
            .iter()
            .filter_map(|(&id, m)| m.as_ref().map(|(t, _)| (id, t.clone())))
            .collect()
    }

    /// The associations of `map` the members joined with, in the state they were joined
    /// in, in the order [`associations`] gives over [`Self::nodes`].
    pub fn map(&self, map: &ShapeMap) -> ShapeMap {
        let mut seen: FxHashSet<(&Term, &crate::ShapeLabel)> = FxHashSet::default();
        let mut out = Vec::new();
        for (term, assoc) in self.members.values().flatten() {
            for &i in assoc {
                let pair = association(map, i, term);
                if seen.insert(pair) {
                    out.push(Association {
                        node: NodeSelector::Term(pair.0.clone()),
                        shape: pair.1.clone(),
                    });
                }
            }
        }
        ShapeMap(out)
    }

    /// The association indices the members keep.
    #[cfg(test)]
    pub fn cached(&self) -> usize {
        self.members.values().flatten().map(|(_, a)| a.len()).sum()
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
