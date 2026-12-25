//! Data graph access over a store [`Snapshot`]: the shared data graph of
//! [`sparkles_core::validation`] (index scans restricted to the graphs that make it up), plus
//! term resolution for shape constants that are not in the store (local ids) and the
//! subclass closure of `sh:class`.

use crate::shapes::Shapes;
use crate::vocab::{rdf, rdfs};
use anyhow::{Result, bail};
use oxrdf::{Graph, Term, Triple};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::id::{Id, Tag};
use sparkles_core::index::{Key, Perm};
use sparkles_core::sparql::value::Value;
use sparkles_core::store::{Chunk, Snapshot};
use sparkles_core::validation::{self, graph_id};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// Terms with local ids.
#[derive(Default)]
struct Locals {
    terms: Vec<Term>,
    index: FxHashMap<Term, Id>,
}

/// The data graph ([`sparkles_core::validation::DataGraph`], whose scans it derefs to) plus
/// the id mapping of a shapes graph's terms.
pub(crate) struct DataGraph {
    graph: validation::DataGraph,
    /// terms that are not in the store; `Id::local(i)` ↔ `locals.terms[i]`. Node
    /// expressions add the terms they compute while a validation runs.
    locals: RwLock<Locals>,
    pub rdf_type: Id,
    pub sub_class_of: Id,
    /// `rdf:first`, `rdf:rest` and `rdf:nil` (local ids when the store lacks them)
    pub rdf_first: Id,
    pub rdf_rest: Id,
    pub rdf_nil: Id,
    /// class → the class and all its subclasses (data graph)
    subclasses: RwLock<FxHashMap<Id, Arc<FxHashSet<Id>>>>,
}

impl std::ops::Deref for DataGraph {
    type Target = validation::DataGraph;
    fn deref(&self) -> &validation::DataGraph {
        &self.graph
    }
}

impl DataGraph {
    pub fn new(
        snap: Arc<Snapshot>,
        data_graph: Option<&str>,
        extra: &[String],
        exclude: &[String],
        shapes: &Shapes,
    ) -> Result<(DataGraph, Vec<Id>)> {
        Self::new_checked(snap, data_graph, extra, exclude, shapes, || Ok(()))
    }

    /// [`DataGraph::new`] reusing `prior`, the ids of the same shapes' terms in another
    /// snapshot `prior_snap` of the same store generation (the other state of a write).
    /// A stored id that this snapshot also has is kept without a lookup. A local id, or
    /// a delta id past this snapshot's vocabulary, is resolved again, in term order, so
    /// the local ids come out as a fresh mapping would assign them. Without a shared
    /// generation the terms are mapped afresh.
    pub fn new_reusing(
        snap: Arc<Snapshot>,
        data_graph: Option<&str>,
        extra: &[String],
        exclude: &[String],
        shapes: &Shapes,
        (prior_snap, prior): (&Snapshot, &[Id]),
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> Result<(DataGraph, Vec<Id>)> {
        let reuse = (Arc::ptr_eq(&snap.generation, &prior_snap.generation)
            && prior.len() == shapes.terms.len())
        .then_some(prior);
        Self::build(snap, data_graph, extra, exclude, shapes, reuse, check)
    }

    pub fn new_checked(
        snap: Arc<Snapshot>,
        data_graph: Option<&str>,
        extra: &[String],
        exclude: &[String],
        shapes: &Shapes,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> Result<(DataGraph, Vec<Id>)> {
        Self::build(snap, data_graph, extra, exclude, shapes, None, check)
    }

    /// The data graph that `opts` selects, without the graphs its grants do not read.
    pub fn selected(
        snap: &Arc<Snapshot>,
        opts: &crate::ValidateOptions,
        shapes: &Shapes,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> Result<(DataGraph, Vec<Id>)> {
        Self::selected_charged(snap, opts, shapes, check, |_| Ok(()))
    }

    /// [`DataGraph::selected`], with the graphs that the grants are decided for charged as
    /// [`restrict`](validation::DataGraph::restrict) describes.
    pub fn selected_charged(
        snap: &Arc<Snapshot>,
        opts: &crate::ValidateOptions,
        shapes: &Shapes,
        check: impl Fn() -> sparkles_core::Result<()>,
        charge: impl Fn(u64) -> sparkles_core::Result<()>,
    ) -> Result<(DataGraph, Vec<Id>)> {
        let (mut data, ids) = Self::new_checked(
            snap.clone(),
            opts.data_graph.as_deref(),
            &opts.extra_graphs,
            &opts.exclude_graphs,
            shapes,
            &check,
        )?;
        if let Some(access) = &opts.graphs {
            data.graph.restrict(access, &check, charge)?;
        }
        Ok((data, ids))
    }

    fn build(
        snap: Arc<Snapshot>,
        data_graph: Option<&str>,
        extra: &[String],
        exclude: &[String],
        shapes: &Shapes,
        reuse: Option<&[Id]>,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> Result<(DataGraph, Vec<Id>)> {
        check()?;
        let graph = validation::DataGraph::new(snap, data_graph, extra, exclude)?;
        check()?;
        let mut d = DataGraph {
            rdf_type: Id::UNDEF,
            sub_class_of: Id::UNDEF,
            rdf_first: Id::UNDEF,
            rdf_rest: Id::UNDEF,
            rdf_nil: Id::UNDEF,
            graph,
            locals: RwLock::new(Locals::default()),
            subclasses: RwLock::new(FxHashMap::default()),
        };
        d.rdf_type = d.resolve(&rdf::TYPE.into_owned().into(), false);
        d.sub_class_of = d.resolve(&rdfs::SUB_CLASS_OF.into_owned().into(), false);
        d.rdf_first = d.resolve(&rdf::FIRST.into_owned().into(), false);
        d.rdf_rest = d.resolve(&rdf::REST.into_owned().into(), false);
        d.rdf_nil = d.resolve(&rdf::NIL.into_owned().into(), false);
        let mut ids = Vec::with_capacity(shapes.terms.len());
        let known = d.snap.dvocab_len;
        for (i, term) in shapes.terms.iter().enumerate() {
            if i % 32 == 0 {
                check()?;
            }
            if let Some(prior) = reuse {
                let id = prior[i];
                let stable = match id.tag() {
                    Tag::Local | Tag::Undef => false,
                    Tag::Delta => id.payload() < known,
                    _ => true,
                };
                if stable {
                    ids.push(id);
                    continue;
                }
            }
            ids.push(d.resolve(term, shapes.bnodes_in_store));
            #[cfg(test)]
            observe_term_mapping();
        }
        check()?;
        Ok((d, ids))
    }

    /// Id of a term: store id if it exists, else a local id.
    pub fn resolve(&mut self, t: &Term, bnodes_in_store: bool) -> Id {
        self.resolve_shared(t, bnodes_in_store)
    }

    /// [`DataGraph::resolve`] for a term computed during a validation.
    pub fn resolve_shared(&self, t: &Term, bnodes_in_store: bool) -> Id {
        if let Some(&id) = self.locals.read().unwrap().index.get(t) {
            return id;
        }
        let stored = match t {
            Term::BlankNode(_) if !bnodes_in_store => None,
            _ => self.snap.lookup_term(t),
        };
        if let Some(id) = stored {
            return id;
        }
        let mut l = self.locals.write().unwrap();
        if let Some(&id) = l.index.get(t) {
            return id;
        }
        let id = Id::local(l.terms.len() as u64);
        l.terms.push(t.clone());
        l.index.insert(t.clone(), id);
        id
    }

    pub fn term(&self, id: Id) -> Option<Term> {
        match id.tag() {
            Tag::Local => self
                .locals
                .read()
                .unwrap()
                .terms
                .get(id.payload() as usize)
                .cloned(),
            _ => self.snap.term(id),
        }
    }

    pub fn value(&self, id: Id) -> Option<Value> {
        self.term(id).map(|t| Value::from_term(&t))
    }

    /// `class` and all its subclasses (rdfs:subClassOf* in the data graph), cached.
    pub fn subclasses(&self, class: Id) -> Result<Arc<FxHashSet<Id>>> {
        self.subclasses_checked(class, || Ok(()))
    }

    pub(crate) fn subclasses_checked(
        &self,
        class: Id,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> Result<Arc<FxHashSet<Id>>> {
        check()?;
        let cached = self.subclasses.read().unwrap().get(&class).cloned();
        if let Some(cached) = cached {
            check()?;
            return Ok(cached);
        }
        let mut set = FxHashSet::default();
        set.insert(class);
        let mut stack = vec![class];
        while let Some(c) = stack.pop() {
            check()?;
            for sub in self.subjects_checked(self.sub_class_of, c, &check)? {
                check()?;
                if set.insert(sub) {
                    stack.push(sub);
                }
            }
        }
        check()?;
        let set = Arc::new(set);
        self.subclasses.write().unwrap().insert(class, set.clone());
        Ok(set)
    }

    /// Is `node` a SHACL instance of `class` (rdf:type/rdfs:subClassOf*)?
    pub fn is_instance(&self, node: Id, class: Id) -> Result<bool> {
        self.is_instance_checked(node, class, || Ok(()))
    }

    pub fn is_instance_checked(
        &self,
        node: Id,
        class: Id,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> Result<bool> {
        let types = self.objects_checked(node, self.rdf_type, &check)?;
        if types.is_empty() {
            return Ok(false);
        }
        for ty in &types {
            check()?;
            if *ty == class {
                return Ok(true);
            }
        }
        let subs = self.subclasses_checked(class, &check)?;
        for ty in types {
            check()?;
            if subs.contains(&ty) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// All SHACL instances of `class`.
    pub fn instances_checked(
        &self,
        class: Id,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> Result<Vec<Id>> {
        let subs = self.subclasses_checked(class, &check)?;
        let mut out = Vec::new();
        let mut seen = FxHashSet::default();
        let mut classes = Vec::new();
        for &class in subs.iter() {
            check()?;
            classes.push(class);
        }
        classes.sort_unstable();
        check()?;
        for c in classes {
            for s in self.subjects_checked(self.rdf_type, c, &check)? {
                check()?;
                if seen.insert(s) {
                    out.push(s);
                }
            }
        }
        Ok(out)
    }

    /// Whether `node` has any `rdf:type` belonging to `classes`, streaming `SPO` without
    /// allocating a `Vec<Id>` and polling `check` across excluded and deleted rows.
    pub(crate) fn has_any_type_checked(
        &self,
        node: Id,
        classes: &FxHashSet<Id>,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> Result<bool> {
        if matches!(node.tag(), Tag::Local | Tag::Undef)
            || matches!(self.rdf_type.tag(), Tag::Local | Tag::Undef)
        {
            return Ok(false);
        }
        let sel = &self.sel;
        let mut found = false;
        self.snap
            .scan_checked(Perm::Spo, &[node.0, self.rdf_type.0], &check, |c| {
                match c {
                    Chunk::Block(b, s, e) => {
                        let objs = &b.cols[2][s..e];
                        let graphs = &b.cols[3][s..e];
                        for i in 0..objs.len() {
                            if i.is_multiple_of(256) {
                                check()?;
                            }
                            if sel.accepts(graphs[i]) && classes.contains(&Id(objs[i])) {
                                found = true;
                                return Ok(false);
                            }
                        }
                    }
                    Chunk::Row(k) => {
                        if sel.accepts(k[3]) && classes.contains(&Id(k[2])) {
                            found = true;
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            })?;
        Ok(found)
    }

    /// Stream distinct objects of `(s, p, ?)` while charging every raw index row against
    /// `budget` and polling `check` before graph filtering and deduplication. Returns
    /// `Ok(true)` if the scan completed or `f` stopped it, or `Ok(false)` if `budget` ran out.
    pub(crate) fn stream_objects_budgeted(
        &self,
        s: Id,
        p: Id,
        budget: &mut usize,
        check: impl Fn() -> sparkles_core::Result<()>,
        mut f: impl FnMut(Id) -> bool,
    ) -> sparkles_core::Result<bool> {
        if matches!(s.tag(), Tag::Local | Tag::Undef) || matches!(p.tag(), Tag::Local | Tag::Undef)
        {
            return Ok(true);
        }
        let sel = &self.sel;
        let mut last: Option<Id> = None;
        let mut budget_hit = false;
        let mut rows = 0usize;
        self.snap
            .scan_checked(Perm::Spo, &[s.0, p.0], &check, |c| {
                match c {
                    Chunk::Block(b, st, en) => {
                        let objs = &b.cols[2][st..en];
                        let graphs = &b.cols[3][st..en];
                        for i in 0..objs.len() {
                            rows += 1;
                            if rows.is_multiple_of(32) {
                                check()?;
                            }
                            if *budget == 0 {
                                budget_hit = true;
                                return Ok(false);
                            }
                            *budget -= 1;
                            if sel.accepts(graphs[i]) {
                                let id = Id(objs[i]);
                                if last != Some(id) {
                                    last = Some(id);
                                    #[cfg(test)]
                                    observe_row();
                                    if !f(id) {
                                        return Ok(false);
                                    }
                                }
                            }
                        }
                    }
                    Chunk::Row(k) => {
                        rows += 1;
                        if rows.is_multiple_of(32) {
                            check()?;
                        }
                        if *budget == 0 {
                            budget_hit = true;
                            return Ok(false);
                        }
                        *budget -= 1;
                        if sel.accepts(k[3]) {
                            let id = Id(k[2]);
                            if last != Some(id) {
                                last = Some(id);
                                #[cfg(test)]
                                observe_row();
                                if !f(id) {
                                    return Ok(false);
                                }
                            }
                        }
                    }
                }
                Ok(true)
            })?;
        Ok(!budget_hit)
    }

    /// Collect distinct objects of `(s, p, ?)` into a caller-reused buffer, polling `check`.
    pub(crate) fn collect_objects_into(
        &self,
        s: Id,
        p: Id,
        out: &mut Vec<Id>,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<()> {
        out.clear();
        if matches!(s.tag(), Tag::Local | Tag::Undef) || matches!(p.tag(), Tag::Local | Tag::Undef)
        {
            return Ok(());
        }
        let sel = &self.sel;
        let mut last: Option<Id> = None;
        self.snap.scan_checked(Perm::Spo, &[s.0, p.0], &check, |c| {
            match c {
                Chunk::Block(b, st, en) => {
                    let objs = &b.cols[2][st..en];
                    let graphs = &b.cols[3][st..en];
                    for i in 0..objs.len() {
                        if i.is_multiple_of(256) {
                            check()?;
                        }
                        if sel.accepts(graphs[i]) {
                            let id = Id(objs[i]);
                            if last != Some(id) {
                                last = Some(id);
                                out.push(id);
                            }
                        }
                    }
                }
                Chunk::Row(k) => {
                    if sel.accepts(k[3]) {
                        let id = Id(k[2]);
                        if last != Some(id) {
                            last = Some(id);
                            out.push(id);
                        }
                    }
                }
            }
            Ok(true)
        })
    }

    /// Collect distinct subjects of `(?, p, o)` into a caller-reused buffer, polling `check`.
    pub(crate) fn collect_subjects_into(
        &self,
        p: Id,
        o: Id,
        out: &mut Vec<Id>,
        check: impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<()> {
        out.clear();
        if matches!(p.tag(), Tag::Local | Tag::Undef) || matches!(o.tag(), Tag::Local | Tag::Undef)
        {
            return Ok(());
        }
        let sel = &self.sel;
        let mut last: Option<Id> = None;
        self.snap.scan_checked(Perm::Pos, &[p.0, o.0], &check, |c| {
            match c {
                Chunk::Block(b, st, en) => {
                    let subjs = &b.cols[2][st..en];
                    let graphs = &b.cols[3][st..en];
                    for i in 0..subjs.len() {
                        if i.is_multiple_of(256) {
                            check()?;
                        }
                        if sel.accepts(graphs[i]) {
                            let id = Id(subjs[i]);
                            if last != Some(id) {
                                last = Some(id);
                                out.push(id);
                            }
                        }
                    }
                }
                Chunk::Row(k) => {
                    if sel.accepts(k[3]) {
                        let id = Id(k[2]);
                        if last != Some(id) {
                            last = Some(id);
                            out.push(id);
                        }
                    }
                }
            }
            Ok(true)
        })
    }
}

/// Read one graph of the store into an oxrdf graph (`None` / `urn:x-arq:DefaultGraph` =
/// the default graph). Blank nodes keep their store labels.
pub(crate) fn read_graph(snap: &Snapshot, graph: Option<&str>) -> Result<Graph> {
    let g = match graph {
        None => Id::DEFAULT_GRAPH,
        Some(iri) => match graph_id(snap, iri) {
            Some(g) => g,
            None => bail!("graph <{iri}> does not exist"),
        },
    };
    read_graph_by_id(snap, g, None)
}

#[cfg(test)]
thread_local! {
    static DEADLINE_CHECKS_LEFT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_deadline_checks_left(checks: Option<usize>) {
    DEADLINE_CHECKS_LEFT.set(checks);
}

thread_local! {
    /// The cancellation of the gate check that reads shapes on this thread, if any.
    static GATE_CANCEL: std::cell::RefCell<Option<sparkles_core::task::Cancellation>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `f` with `cancel` as the cancellation of the deadline checks on this thread, so
/// that the gate readers and parsers that take a deadline
/// ([`Shapes::from_store_for_gate`](crate::Shapes::from_store_for_gate) and
/// [`Shapes::parse_for_gate`](crate::Shapes::parse_for_gate)) also stop with
/// [`Error::Cancelled`](sparkles_core::Error::Cancelled) once a source of it is set. The previous
/// cancellation is restored when `f` returns or unwinds.
pub fn with_gate_cancel<R>(
    cancel: Option<sparkles_core::task::Cancellation>,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<sparkles_core::task::Cancellation>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            GATE_CANCEL.with(|c| *c.borrow_mut() = previous);
        }
    }
    let _restore = Restore(GATE_CANCEL.with(|c| std::mem::replace(&mut *c.borrow_mut(), cancel)));
    f()
}

fn gate_cancelled() -> bool {
    GATE_CANCEL.with(|c| c.borrow().as_ref().is_some_and(|c| c.check().is_err()))
}

pub(crate) fn check_deadline(deadline: Option<Instant>) -> sparkles_core::Result<()> {
    if gate_cancelled() {
        return Err(sparkles_core::Error::Cancelled);
    }
    #[cfg(test)]
    if DEADLINE_CHECKS_LEFT.with(|left| match left.get() {
        Some(0) => true,
        Some(n) => {
            left.set(Some(n - 1));
            false
        }
        None => false,
    }) {
        return Err(sparkles_core::Error::Timeout);
    }
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return Err(sparkles_core::Error::Timeout);
    }
    Ok(())
}

/// Read the graph at a pinned physical id and preserve the store's blank-node labels.
pub(crate) fn read_graph_by_id(snap: &Snapshot, g: Id, deadline: Option<Instant>) -> Result<Graph> {
    check_deadline(deadline)?;
    let mut out = Graph::new();
    snap.scan_checked(
        Perm::Gspo,
        &[g.0],
        || check_deadline(deadline),
        |c| {
            check_deadline(deadline)?;
            let mut add = |k: Key| -> sparkles_core::Result<()> {
                let q = Perm::Gspo.to_quad(&k);
                let q = snap.quad_to_terms(&q).ok_or_else(|| {
                    sparkles_core::Error::invalid(format!("cannot decode quad {q:?}"))
                })?;
                out.insert(&Triple::new(q.subject, q.predicate, q.object));
                Ok(())
            };
            match c {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        if i % 32 == 0 {
                            check_deadline(deadline)?;
                        }
                        add(b.key(i))?;
                    }
                }
                Chunk::Row(k) => add(k)?,
            }
            Ok(true)
        },
    )?;
    check_deadline(deadline)?;
    Ok(out)
}

#[cfg(test)]
pub(crate) struct ScopedDeadlineChecks;

#[cfg(test)]
impl ScopedDeadlineChecks {
    pub(crate) fn expire_after(checks: usize) -> Self {
        set_deadline_checks_left(Some(checks));
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedDeadlineChecks {
    fn drop(&mut self) {
        set_deadline_checks_left(None);
    }
}

#[cfg(test)]
pub(crate) fn scan_fixture() -> (
    sparkles_core::store::Store,
    Arc<Snapshot>,
    Arc<Snapshot>,
    Id,
) {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::fmt::Write;

    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });
    let mut nq = String::new();
    for i in 0..4096 {
        writeln!(nq, "<urn:s:{i}> <urn:p> <urn:o:{i}> <urn:shapes> .").unwrap();
    }
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    let before = store.snapshot();
    assert_eq!(before.len(), 4096);
    assert_eq!(before.delta.inserts(), 0);
    let g = before.lookup_iri("urn:shapes").unwrap();
    let mut txn = store.write();
    for key in before.scan_keys(Perm::Gspo, &[g.0]).unwrap() {
        assert!(txn.delete(Perm::Gspo.to_quad(&key)).unwrap());
    }
    txn.commit().unwrap();
    let after = store.snapshot();
    assert_eq!(after.delta.deletes(), 4096);
    assert_eq!(after.count(Perm::Gspo, &[g.0]).unwrap(), 0);
    (store, before, after, g)
}

#[cfg(test)]
mod control_tests {
    use super::*;

    /// A merge gate's cancel stops the shapes reader of a SHACL check (C31), not only its
    /// deadline.
    #[test]
    fn a_gate_cancel_stops_the_shapes_reader() {
        let (_store, before, _after, _graph) = scan_fixture();
        let deadline = Instant::now().checked_add(std::time::Duration::from_secs(60));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let cancel = sparkles_core::task::Cancellation::from_flags([flag]);
        let read = with_gate_cancel(Some(cancel), || {
            crate::Shapes::from_store_for_gate(&before, "urn:shapes", deadline)
        });
        assert!(
            matches!(
                read.as_ref().err().and_then(|e| e.downcast_ref()),
                Some(sparkles_core::Error::Cancelled)
            ),
            "the shapes reader ignored the cancel: {:?}",
            read.as_ref().err()
        );
        // the cancellation is gone once the scope ends
        assert!(!gate_cancelled());
    }

    #[test]
    fn pinned_graph_load_expires_inside_deleted_rows() {
        let (_store, before, after, graph) = scan_fixture();
        let deadline = Instant::now().checked_add(std::time::Duration::from_secs(60));
        assert_eq!(
            read_graph_by_id(&before, graph, deadline).unwrap().len(),
            4096
        );
        assert!(
            read_graph_by_id(&after, graph, deadline)
                .unwrap()
                .is_empty()
        );
        let _clock = ScopedDeadlineChecks::expire_after(8);
        let result = read_graph_by_id(&after, graph, deadline);
        assert!(
            matches!(
                result.as_ref().err().and_then(|e| e.downcast_ref()),
                Some(sparkles_core::Error::Timeout)
            ),
            "read finished without a raw-scan timeout: {result:?}"
        );
    }
}

#[cfg(test)]
thread_local! {
    static SETUP_MAPPING: std::cell::RefCell<(usize, Option<Arc<std::sync::atomic::AtomicBool>>)> =
        const { std::cell::RefCell::new((0, None)) };
}

#[cfg(test)]
pub(crate) fn observe_mapping_with(flag: Option<Arc<std::sync::atomic::AtomicBool>>) {
    SETUP_MAPPING.with(|state| state.replace((0, flag)));
}

#[cfg(test)]
pub(crate) fn mapped_terms() -> usize {
    SETUP_MAPPING.with(|state| state.borrow().0)
}

#[cfg(test)]
thread_local! {
    /// rows the streaming scans of this thread have read
    static ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn observe_row() {
    ROWS.with(|r| r.set(r.get() + 1));
}

/// Rows read by streaming dependency scans on this thread since the last call.
#[cfg(test)]
pub(crate) fn take_rows_streamed() -> usize {
    ROWS.with(|r| r.replace(0))
}

#[cfg(test)]
fn observe_term_mapping() {
    SETUP_MAPPING.with(|state| {
        let mut state = state.borrow_mut();
        state.0 += 1;
        if state.0 == 5
            && let Some(flag) = state.1.take()
        {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
}

#[cfg(test)]
mod reuse_tests {
    use super::*;
    use sparkles_core::sparql::QueryOptions;
    use sparkles_core::sparql::update::update;
    use sparkles_core::store::{Store, StoreOptions};

    /// Reusing the mapping of the other state of a write gives the ids a fresh mapping
    /// gives, local ids included, in both directions, while resolving only the terms
    /// whose ids the other state cannot share.
    #[test]
    fn reused_mapping_equals_a_fresh_one() {
        let shapes = Shapes::parse(
            "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
             ex:S a sh:NodeShape ; sh:targetNode ex:old , ex:new , ex:never ;
               sh:property [ sh:path ex:p ; sh:in ( ex:old ex:new \"lit-new\" \"lit-never\" 7 ) ] ;
               sh:property [ sh:path ex:q ; sh:hasValue [ ] ] .",
            crate::RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let store = Store::in_memory(StoreOptions::default());
        let q = QueryOptions::default();
        update(
            &store,
            "PREFIX ex: <http://ex.org/> INSERT DATA { ex:old ex:p ex:old }",
            &q,
        )
        .unwrap();
        let base = store.snapshot();
        update(
            &store,
            "PREFIX ex: <http://ex.org/> INSERT DATA { ex:new ex:p \"lit-new\" }",
            &q,
        )
        .unwrap();
        let view = store.snapshot();
        assert!(Arc::ptr_eq(&base.generation, &view.generation));
        let fresh = |snap: &Arc<Snapshot>| {
            observe_mapping_with(None);
            let (_, ids) = DataGraph::new(snap.clone(), None, &[], &[], &shapes).unwrap();
            (ids, mapped_terms())
        };
        let (post, _) = fresh(&view);
        let (pre, pre_mapped) = fresh(&base);
        // the state before the write, from the one after it
        observe_mapping_with(None);
        let (_, reused) = DataGraph::new_reusing(
            base.clone(),
            None,
            &[],
            &[],
            &shapes,
            (&view, &post),
            || Ok(()),
        )
        .unwrap();
        assert_eq!(reused, pre);
        let resolved = mapped_terms();
        assert!(
            resolved < pre_mapped,
            "{resolved} of {pre_mapped} terms resolved"
        );
        // ex:new and "lit-new" are store ids after the write and local ids before it
        assert!(
            post.iter()
                .zip(&pre)
                .any(|(a, b)| a.tag() != Tag::Local && b.tag() == Tag::Local)
        );
        // the state after the write, from the one before it
        let (_, reused) =
            DataGraph::new_reusing(view.clone(), None, &[], &[], &shapes, (&base, &pre), || {
                Ok(())
            })
            .unwrap();
        assert_eq!(reused, post);
    }
}
