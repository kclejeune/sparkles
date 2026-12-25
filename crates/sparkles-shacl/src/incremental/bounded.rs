//! Early-bounded reverse-path traversal for affected-target discovery.

use super::CPath;
use crate::ValidateOptions;
use crate::data::DataGraph;
use crate::validate::Meter;
use rustc_hash::FxHashSet;
use sparkles_core::error::{Budget, BudgetKind, Error, Result};
use sparkles_core::id::{Id, Tag};
use sparkles_core::index::Perm;
use sparkles_core::store::Chunk;
use sparkles_core::view_contract::budget::budget_error;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// One allowance is shared by all paths, shapes and both snapshots. Every scanned
/// row and retained frontier entry is charged before it can grow a collection.
pub(crate) struct Work<'a> {
    opts: &'a ValidateOptions,
    deadline: Option<Instant>,
    limit: u64,
    used: u64,
}

impl<'a> Work<'a> {
    pub(crate) fn new(opts: &'a ValidateOptions, limit: u64) -> Self {
        Self {
            opts,
            deadline: crate::validate::normalize_deadline(
                opts.deadline,
                opts.timeout,
                Instant::now(),
            ),
            limit,
            used: 0,
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
        check_controls(self.opts, self.deadline)
    }

    /// F7 also limits intermediate frontiers and scan rows. One logical visit
    /// can require several structural and retention steps.
    pub(crate) fn reverse(opts: &'a ValidateOptions, visits: usize) -> Self {
        Self::new(opts, (visits as u64).saturating_mul(8))
    }

    /// Run an engine that counts its work on `meter`, starting from what is used so far.
    pub(super) fn metered<T>(&mut self, meter: &Meter, run: impl FnOnce() -> T) -> T {
        meter.used.store(self.used, Ordering::Relaxed);
        let out = run();
        self.used = meter.used.load(Ordering::Relaxed);
        out
    }

    pub(super) fn meter(&self) -> Meter {
        Meter {
            used: Arc::new(AtomicU64::new(self.used)),
            limit: self.limit,
        }
    }

    pub(crate) fn charge(&mut self) -> Result<()> {
        self.charge_units(1)
    }

    pub(super) fn charge_units(&mut self, units: u64) -> Result<()> {
        self.check()?;
        let requested = self.used.saturating_add(units);
        if requested > self.limit {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::ValidationWork,
                limit: self.limit,
                requested,
            }));
        }
        self.used = requested;
        Ok(())
    }
}

pub(super) fn check_controls(opts: &ValidateOptions, deadline: Option<Instant>) -> Result<()> {
    if let Some(c) =
        crate::validate::merge_cancellation(opts.cancel.as_ref(), opts.cancellation.as_ref())
    {
        c.check()?;
    }
    crate::data::check_deadline(deadline)
}

fn push(out: &mut Vec<Id>, seen: &mut FxHashSet<Id>, n: Id, work: &mut Work<'_>) -> Result<()> {
    if !seen.contains(&n) {
        work.charge()?;
        seen.insert(n);
        out.push(n);
    }
    Ok(())
}

/// Unlike `CPath::eval`, this never materializes an entire high-degree predicate
/// step before the caller can enforce its allowance.
#[cfg(test)]
pub(crate) fn eval(
    path: &CPath,
    data: &DataGraph,
    node: Id,
    inverse: bool,
    work: &mut Work<'_>,
) -> Result<Vec<Id>> {
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    visit(path, data, node, inverse, work, &mut |n, work| {
        push(&mut out, &mut seen, n, work)
    })?;
    Ok(out)
}

pub(crate) fn visit<'w>(
    path: &CPath,
    data: &DataGraph,
    node: Id,
    inverse: bool,
    work: &mut Work<'w>,
    emit: &mut dyn FnMut(Id, &mut Work<'w>) -> Result<()>,
) -> Result<()> {
    work.charge()?;
    match path {
        CPath::Pred(p) => {
            if matches!(node.tag(), Tag::Local | Tag::Undef)
                || matches!(p.tag(), Tag::Local | Tag::Undef)
            {
                return Ok(());
            }
            let (perm, prefix) = if inverse {
                (Perm::Pos, [p.0, node.0])
            } else {
                (Perm::Spo, [node.0, p.0])
            };
            project_visit(data, perm, &prefix, &[2], work, emit)?;
        }
        CPath::Inverse(p) => visit(p, data, node, !inverse, work, emit)?,
        CPath::Alt(paths) => {
            for p in paths {
                visit(p, data, node, inverse, work, emit)?;
            }
        }
        CPath::Seq(paths) => {
            if paths.is_empty() {
                return emit(node, work);
            }
            work.charge()?;
            let mut current = vec![node];
            for step in 0..paths.len() {
                let i = if inverse {
                    paths.len() - step - 1
                } else {
                    step
                };
                if step + 1 == paths.len() {
                    for n in current {
                        visit(&paths[i], data, n, inverse, work, emit)?;
                    }
                    return Ok(());
                }
                let mut next = Vec::new();
                let mut next_seen = FxHashSet::default();
                for n in current {
                    visit(&paths[i], data, n, inverse, work, &mut |v, work| {
                        push(&mut next, &mut next_seen, v, work)
                    })?;
                }
                current = next;
                if current.is_empty() {
                    break;
                }
            }
        }
        CPath::ZeroOrOne(p) => {
            emit(node, work)?;
            visit(p, data, node, inverse, work, emit)?;
        }
        CPath::ZeroOrMore(p) | CPath::OneOrMore(p) => {
            let mut seen = FxHashSet::default();
            if matches!(path, CPath::ZeroOrMore(_)) {
                emit(node, work)?;
                work.charge()?;
                seen.insert(node);
            }
            work.charge()?;
            let mut frontier = vec![node];
            while let Some(n) = frontier.pop() {
                visit(p, data, n, inverse, work, &mut |v, work| {
                    if !seen.contains(&v) {
                        emit(v, work)?;
                        work.charge()?;
                        seen.insert(v);
                        frontier.push(v);
                    }
                    Ok(())
                })?;
            }
        }
    }
    Ok(())
}

pub(crate) fn project_visit<'w>(
    data: &DataGraph,
    perm: Perm,
    prefix: &[u64],
    columns: &[usize],
    work: &mut Work<'w>,
    emit: &mut dyn FnMut(Id, &mut Work<'w>) -> Result<()>,
) -> Result<()> {
    if prefix
        .iter()
        .any(|&n| matches!(Id(n).tag(), Tag::Local | Tag::Undef))
    {
        return Ok(());
    }
    let opts = work.opts;
    let deadline = work.deadline;
    data.snap.scan_checked(
        perm,
        prefix,
        || check_controls(opts, deadline),
        |chunk| {
            work.check()?;
            let mut row = |k: &[u64; 4]| -> Result<()> {
                work.charge()?;
                #[cfg(test)]
                crate::data::observe_row();
                if data.sel.accepts(k[3]) {
                    for &column in columns {
                        emit(Id(k[column]), work)?;
                    }
                }
                Ok(())
            };
            match chunk {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        row(&b.key(i))?;
                    }
                }
                Chunk::Row(k) => row(&k)?,
            }
            Ok(true)
        },
    )
}

pub(crate) fn exists(
    data: &DataGraph,
    perm: Perm,
    prefix: &[u64],
    work: &mut Work<'_>,
) -> Result<bool> {
    if prefix
        .iter()
        .any(|&n| matches!(Id(n).tag(), Tag::Local | Tag::Undef))
    {
        return Ok(false);
    }
    let mut found = false;
    let opts = work.opts;
    let deadline = work.deadline;
    data.snap.scan_checked(
        perm,
        prefix,
        || check_controls(opts, deadline),
        |chunk| {
            work.check()?;
            let mut row = |k: &[u64; 4]| -> Result<bool> {
                work.charge()?;
                found = data.sel.accepts(k[3]);
                Ok(!found)
            };
            match chunk {
                Chunk::Block(b, s, e) => {
                    for i in s..e {
                        if !row(&b.key(i))? {
                            return Ok(false);
                        }
                    }
                }
                Chunk::Row(k) => {
                    if !row(&k)? {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        },
    )?;
    Ok(found)
}

/// Stream one index projection, admitting retained values before growth and checking
/// controls even while rows from excluded graphs are skipped.
pub(crate) fn project(
    data: &DataGraph,
    perm: Perm,
    prefix: &[u64],
    columns: &[usize],
    work: &mut Work<'_>,
) -> Result<Vec<Id>> {
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    project_visit(data, perm, prefix, columns, work, &mut |n, work| {
        push(&mut out, &mut seen, n, work)
    })?;
    Ok(out)
}

/// Walk rdf:type/rdfs:subClassOf* with one visited set shared by all direct
/// types. Diamonds and cycles only expand a class once per membership check.
pub(super) fn class_member(
    data: &DataGraph,
    focus: Id,
    class: Id,
    work: &mut Work<'_>,
) -> Result<bool> {
    let mut seen = FxHashSet::default();
    let mut stack = Vec::new();
    let mut node = focus;
    let mut predicate = data.rdf_type;
    loop {
        work.charge()?;
        project_visit(
            data,
            Perm::Spo,
            &[node.0, predicate.0],
            &[2],
            work,
            &mut |v, work| push(&mut stack, &mut seen, v, work),
        )?;
        if seen.contains(&class) {
            return Ok(true);
        }
        let Some(next) = stack.pop() else {
            return Ok(false);
        };
        node = next;
        predicate = data.sub_class_of;
    }
}

pub(crate) fn instances_visit<'a>(
    data: &DataGraph,
    class: Id,
    work: &mut Work<'a>,
    emit: &mut dyn FnMut(Id, &mut Work<'a>) -> Result<()>,
) -> Result<()> {
    let path = CPath::Seq(vec![
        CPath::Inverse(Box::new(CPath::ZeroOrMore(Box::new(CPath::Pred(
            data.sub_class_of,
        ))))),
        CPath::Inverse(Box::new(CPath::Pred(data.rdf_type))),
    ]);
    visit(&path, data, class, false, work, emit)
}

pub(crate) fn instances(data: &DataGraph, class: Id, work: &mut Work<'_>) -> Result<Vec<Id>> {
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    instances_visit(data, class, work, &mut |n, work| {
        push(&mut out, &mut seen, n, work)
    })?;
    Ok(out)
}

fn compile(path: &super::PropertyPath, data: &DataGraph, work: &mut Work<'_>) -> Result<CPath> {
    use super::PropertyPath as P;
    work.charge()?;
    Ok(match path {
        P::Predicate(p) => CPath::Pred(data.snap.lookup_iri(p.as_str()).unwrap_or(Id::UNDEF)),
        P::Inverse(p) => CPath::Inverse(Box::new(compile(p, data, work)?)),
        P::ZeroOrMore(p) => CPath::ZeroOrMore(Box::new(compile(p, data, work)?)),
        P::OneOrMore(p) => CPath::OneOrMore(Box::new(compile(p, data, work)?)),
        P::ZeroOrOne(p) => CPath::ZeroOrOne(Box::new(compile(p, data, work)?)),
        P::Sequence(paths) | P::Alternative(paths) => {
            let mut out = Vec::new();
            for path in paths {
                work.charge()?;
                out.push(compile(path, data, work)?);
            }
            if matches!(path, P::Sequence(_)) {
                CPath::Seq(out)
            } else {
                CPath::Alt(out)
            }
        }
    })
}

/// Keep the admitted delta itself in predicate order. Both directions use the
/// same range, so a group never has to scan unrelated changes or copy a bucket.
#[derive(Default)]
pub(super) struct Delta {
    rows: Vec<[Id; 3]>,
    // Keep the reservation until after the buffer drops, including on errors.
    lease: Option<sparkles_budget::MemoryLease>,
}

impl Delta {
    pub(super) fn push(&mut self, row: [Id; 3], work: &mut Work<'_>) -> Result<()> {
        work.charge()?;
        if self.rows.len() == self.rows.capacity() {
            let additional = self.rows.len().max(4);
            let bytes = (additional + self.rows.len()).saturating_mul(size_of::<[Id; 3]>()) as u64;
            let peak = bytes.saturating_add(size_of_val(self.rows.as_slice()) as u64);
            if let Some(limit) = work.opts.query_memory
                && peak > limit
            {
                return Err(Error::BudgetExceeded(Budget {
                    kind: BudgetKind::Memory,
                    limit,
                    requested: peak,
                }));
            }
            // Cover the peak while reallocating, then release the old buffer.
            let next = work
                .opts
                .query_memory_parent
                .as_ref()
                .map(|parent| parent.reserve(bytes))
                .transpose()
                .map_err(budget_error)?;
            self.rows.reserve_exact(additional);
            self.lease = next;
        }
        self.rows.push(row);
        Ok(())
    }

    fn starts(
        &self,
        preds: &super::Preds,
        side: usize,
        data: &DataGraph,
        work: &mut Work<'_>,
        mut emit: impl FnMut(Id, &mut Work<'_>) -> Result<()>,
    ) -> Result<()> {
        if preds.any {
            for row in &self.rows {
                work.charge()?;
                emit(row[side], work)?;
            }
        } else {
            for name in &preds.set {
                work.charge()?;
                let Some(p) = data.snap.lookup_iri(name.as_str()) else {
                    continue;
                };
                let start = self.rows.partition_point(|row| row[1] < p);
                for row in &self.rows[start..] {
                    work.charge()?;
                    if row[1] != p {
                        break;
                    }
                    emit(row[side], work)?;
                }
            }
        }
        Ok(())
    }
}

/// The shapes with a disconnected query pattern that a change matches. Such a change can
/// alter the result at every target of the shape.
fn watched(
    model: &super::Model,
    changes: &Delta,
    data: &DataGraph,
    work: &mut Work<'_>,
) -> Result<FxHashSet<crate::shapes::ShapeId>> {
    let mut out = FxHashSet::default();
    for (name, watches) in &model.watched {
        work.charge()?;
        let Some(p) = data.snap.lookup_iri(name.as_str()) else {
            continue;
        };
        let start = changes.rows.partition_point(|row| row[1] < p);
        for row in changes.rows[start..].iter().take_while(|row| row[1] == p) {
            for &(si, index) in watches {
                work.charge()?;
                let watch = &model.watches[index];
                let matches = |node: &Option<oxrdf::NamedNode>, id: Id| {
                    node.as_ref()
                        .is_none_or(|n| data.snap.lookup_iri(n.as_str()) == Some(id))
                };
                if !out.contains(&si)
                    && matches(&watch.subject, row[0])
                    && matches(&watch.object, row[2])
                {
                    work.charge()?;
                    out.insert(si);
                }
            }
        }
    }
    Ok(out)
}

/// Conservative candidate roots per localized shape. Global shapes are marked
/// separately and require complete bounded actual-target admission by the caller.
/// Both data states use the vocabulary of one writer's before/after snapshots.
pub(super) fn candidates(
    model: &super::Model,
    states: [&DataGraph; 2],
    mut changes: Delta,
    touched: &[Id],
    work: &mut Work<'_>,
) -> Result<Vec<Option<Vec<Id>>>> {
    use super::{FxHashMap, Plan};
    let post = states[0];

    if model.uses_classes() {
        let sub = post.snap.lookup_iri(super::rdfs::SUB_CLASS_OF.as_str());
        if let Some(sub) = sub {
            let ty = post
                .snap
                .lookup_iri(super::rdf::TYPE.as_str())
                .unwrap_or(Id::UNDEF);
            let class_instances = CPath::Seq(vec![
                CPath::Inverse(Box::new(CPath::ZeroOrMore(Box::new(CPath::Pred(sub))))),
                CPath::Inverse(Box::new(CPath::Pred(ty))),
            ]);
            let mut seen = FxHashSet::default();
            for i in 0..changes.rows.len() {
                let [class, p, _] = changes.rows[i];
                work.charge()?;
                if p != sub {
                    continue;
                }
                for data in states {
                    visit(
                        &class_instances,
                        data,
                        class,
                        false,
                        work,
                        &mut |instance, work| {
                            if !seen.contains(&instance) {
                                changes.push([instance, ty, class], work)?;
                                seen.insert(instance);
                            }
                            Ok(())
                        },
                    )?;
                }
            }
        }
    }
    sparkles_budget::sort_checked_by(
        &mut changes.rows,
        || work.check(),
        |a, b| Ok(a[1].cmp(&b[1])),
    )?;
    let mut cache = FxHashMap::default();
    let mut selections = Vec::new();
    let watched = watched(model, &changes, post, work)?;
    for (si, plan) in model.plans.iter().enumerate() {
        work.charge()?;
        let Some(Plan::Local(groups)) = plan else {
            selections.push(None);
            continue;
        };
        if watched.contains(&si) {
            selections.push(None);
            continue;
        }
        let mut nodes = Vec::new();
        let mut seen = FxHashSet::default();
        for group in groups {
            work.charge()?;
            let mut starts = Vec::new();
            let mut starts_seen = FxHashSet::default();
            // Forms validate every constraint on resources whose shape reads a
            // directly touched node, including pre-existing failures on another
            // property of that node. Exact predicate deltas alone are insufficient.
            for &n in touched {
                work.charge()?;
                push(&mut starts, &mut starts_seen, n, work)?;
            }
            for (preds, side) in [(&group.out, 0), (&group.inn, 2)] {
                changes.starts(preds, side, post, work, |n, work| {
                    push(&mut starts, &mut starts_seen, n, work)
                })?;
            }
            if starts.is_empty() {
                continue;
            }
            if group.prefix.is_empty() {
                for n in starts {
                    work.charge()?;
                    push(&mut nodes, &mut seen, n, work)?;
                }
                continue;
            }
            if !cache.contains_key(group.prefix.as_slice()) {
                work.charge()?;
                let mut prefix = Vec::new();
                for p in &group.prefix {
                    work.charge()?;
                    prefix.push(compile(p, post, work)?);
                }
                cache.insert(
                    group.prefix.as_slice(),
                    CPath::Inverse(Box::new(CPath::Seq(prefix))),
                );
            }
            let path = &cache[group.prefix.as_slice()];
            for start in starts {
                for data in states {
                    visit(path, data, start, false, work, &mut |n, work| {
                        push(&mut nodes, &mut seen, n, work)
                    })?;
                }
            }
        }
        sparkles_budget::sort_checked(&mut nodes, || work.check())?;
        selections.push(Some(nodes));
    }
    Ok(selections)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RdfFormat, Shapes};
    use oxrdf::NamedNode;
    use sparkles_core::io::Source;
    use sparkles_core::store::{Store, StoreOptions};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn data(text: &str, opts: &ValidateOptions) -> DataGraph {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                text.as_bytes().to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let shapes = Shapes::parse("", RdfFormat::Turtle, None).unwrap();
        DataGraph::new(
            store.snapshot(),
            opts.data_graph.as_deref(),
            &opts.extra_graphs,
            &opts.exclude_graphs,
            &shapes,
        )
        .unwrap()
        .0
    }

    fn id(data: &DataGraph, name: &str) -> Id {
        data.snap
            .lookup_iri(&format!("http://ex.org/{name}"))
            .unwrap()
    }

    #[test]
    fn class_membership_shares_the_cyclic_frontier_across_direct_types() {
        let opts = ValidateOptions::default();
        let graph = data(
            "@prefix ex: <http://ex.org/> .
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            ex:a a ex:b, ex:c . ex:b rdfs:subClassOf ex:d .
            ex:c rdfs:subClassOf ex:d . ex:d rdfs:subClassOf ex:b .",
            &opts,
        );
        let a = id(&graph, "a");
        let mut work = Work::new(&opts, 12);
        assert!(!class_member(&graph, a, a, &mut work).unwrap());
        for class in ["b", "c", "d"] {
            assert!(class_member(&graph, a, id(&graph, class), &mut Work::new(&opts, 12)).unwrap());
        }
        assert!(matches!(
            class_member(&graph, a, a, &mut Work::new(&opts, 11)),
            Err(Error::BudgetExceeded(_))
        ));
    }

    #[test]
    fn predicate_ranges_skip_unrelated_changes_and_poll_duplicate_starts() {
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ValidateOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let graph = data("<urn:a> <urn:p> <urn:b> . <urn:c> <urn:q> <urn:d> .", &opts);
        let p = graph.snap.lookup_iri("urn:p").unwrap();
        let q = graph.snap.lookup_iri("urn:q").unwrap();
        let preds = super::super::Preds {
            any: false,
            set: vec![NamedNode::new("urn:p").unwrap()],
        };
        let mut delta = Delta::default();
        let mut work = Work::new(&opts, 2000);
        for _ in 0..1000 {
            delta.push([p, q, p], &mut work).unwrap();
        }
        for _ in 0..100 {
            delta.push([p, p, q], &mut work).unwrap();
        }
        delta.rows.sort_unstable_by_key(|r| r[1]);
        let mut work = Work::new(&opts, 102);
        delta
            .starts(&preds, 2, &graph, &mut work, |n, _| {
                assert_eq!(n, q);
                Ok(())
            })
            .unwrap();
        let mut work = Work::new(&opts, 102);
        let mut visited = 0;
        let result = delta.starts(&preds, 0, &graph, &mut work, |n, _| {
            assert_eq!(n, p);
            visited += 1;
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(visited, 1);
    }

    #[test]
    fn delta_refuses_growth_before_allocation_and_releases_on_error() {
        use sparkles_budget::{MemoryDomain, ParentRefused, Scope};
        use std::sync::atomic::AtomicU64;
        let live = Arc::new(AtomicU64::new(0));
        let reserve = live.clone();
        let release = live.clone();
        let limit = 4 * size_of::<[Id; 3]>() as u64;
        let parent = MemoryDomain::new().parent(
            move |bytes| {
                if bytes + reserve.load(Ordering::Relaxed) > limit {
                    return Err(ParentRefused::Limit {
                        limit,
                        requested: bytes,
                        scope: Scope::Work,
                    });
                }
                reserve.fetch_add(bytes, Ordering::Relaxed);
                Ok(())
            },
            move |bytes| {
                release.fetch_sub(bytes, Ordering::Relaxed);
            },
        );
        let opts = ValidateOptions {
            query_memory_parent: Some(parent),
            ..Default::default()
        };
        let mut work = Work::new(&opts, 100);
        let mut delta = Delta::default();
        for _ in 0..4 {
            delta.push([Id::UNDEF; 3], &mut work).unwrap();
        }
        assert_eq!(live.load(Ordering::Relaxed), limit);
        assert!(matches!(
            delta.push([Id::UNDEF; 3], &mut work),
            Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::ServerMemory,
                ..
            }))
        ));
        assert_eq!(delta.rows.capacity(), 4);
        drop(delta);
        assert_eq!(live.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn localized_candidates_find_far_targets_and_deleted_connecting_paths() {
        use crate::incremental::Model;
        use oxrdf::{Literal, Term};
        use sparkles_core::sparql::{QueryOptions, update};
        let store = Store::in_memory(StoreOptions::default());
        store.load(&[Source::from_bytes(b"@prefix ex: <http://ex.org/> . ex:r ex:a ex:b . ex:b ex:b ex:c . ex:c ex:c ex:d . ex:d ex:value \"old\" .".to_vec(), RdfFormat::Turtle, None)]).unwrap();
        let before = store.snapshot();
        update::update(&store, "PREFIX ex: <http://ex.org/> DELETE DATA { ex:c ex:c ex:d } ; INSERT DATA { ex:d ex:value \"new\" }", &QueryOptions::default()).unwrap();
        let after = store.snapshot();
        let shapes = Shapes::parse("@prefix ex: <http://ex.org/> . @prefix sh: <http://www.w3.org/ns/shacl#> . ex:S a sh:NodeShape ; sh:targetNode ex:r ; sh:property [ sh:path (ex:a ex:b ex:c ex:value) ; sh:maxCount 1 ] .", RdfFormat::Turtle, None).unwrap();
        let model = Model::new(&shapes);
        let post = DataGraph::new(after.clone(), None, &[], &[], &shapes)
            .unwrap()
            .0;
        let pre = DataGraph::new(before, None, &[], &[], &shapes).unwrap().0;
        let changes = [[
            id(&post, "d"),
            id(&post, "value"),
            after
                .lookup_term(&Term::Literal(Literal::new_simple_literal("new")))
                .unwrap(),
        ]];
        let opts = ValidateOptions::default();
        let selected = candidates(
            &model,
            [&post, &pre],
            Delta {
                rows: changes.into(),
                lease: None,
            },
            &[],
            &mut Work::new(&opts, 10_000),
        )
        .unwrap();
        let si = shapes
            .shapes
            .iter()
            .position(|s| s.node == Term::NamedNode(NamedNode::new("http://ex.org/S").unwrap()))
            .unwrap();
        assert!(
            selected[si].as_ref().unwrap().contains(&id(&post, "r")),
            "pre-state reverse paths must retain the far target"
        );
    }

    #[test]
    fn bounded_paths_match_existing_evaluator_for_every_operator_and_inverse() {
        let opts = ValidateOptions::default();
        let data = data(
            "@prefix ex: <http://ex.org/> . ex:a ex:p ex:b, ex:c . ex:b ex:p ex:c . ex:c ex:p ex:a . ex:b ex:q ex:d .",
            &opts,
        );
        let p = CPath::Pred(id(&data, "p"));
        let q = CPath::Pred(id(&data, "q"));
        let paths = [
            p.clone(),
            CPath::Inverse(Box::new(p.clone())),
            CPath::Alt(vec![p.clone(), q.clone()]),
            CPath::Seq(vec![p.clone(), q]),
            CPath::ZeroOrOne(Box::new(p.clone())),
            CPath::ZeroOrMore(Box::new(p.clone())),
            CPath::OneOrMore(Box::new(p)),
        ];
        for path in paths {
            for inverse in [false, true] {
                let ordinary = if inverse {
                    CPath::Inverse(Box::new(path.clone()))
                } else {
                    path.clone()
                };
                let mut expected = ordinary.eval(&data, id(&data, "a")).unwrap();
                let mut actual = eval(
                    &path,
                    &data,
                    id(&data, "a"),
                    inverse,
                    &mut Work::new(&opts, 10_000),
                )
                .unwrap();
                expected.sort_unstable();
                actual.sort_unstable();
                assert_eq!(actual, expected, "{path:?}, inverse={inverse}");
            }
        }
    }

    #[test]
    fn dense_predicate_refuses_during_scan_and_shares_work_across_calls() {
        let opts = ValidateOptions::default();
        let mut text = String::from("@prefix ex: <http://ex.org/> .\n");
        for n in 0..10_000 {
            text.push_str(&format!("ex:a ex:p ex:n{n} .\n"));
        }
        let data = data(&text, &opts);
        let path = CPath::Pred(id(&data, "p"));
        let mut work = Work::new(&opts, 32);
        let error = eval(&path, &data, id(&data, "a"), false, &mut work).unwrap_err();
        assert!(matches!(
            error,
            Error::BudgetExceeded(Budget {
                kind: BudgetKind::ValidationWork,
                limit: 32,
                requested: 33
            })
        ));
        assert_eq!(work.used, 32);
        assert!(matches!(
            eval(&path, &data, id(&data, "a"), false, &mut work),
            Err(Error::BudgetExceeded(_))
        ));
    }

    #[test]
    fn selected_graphs_filter_before_path_deduplication() {
        let opts = ValidateOptions {
            data_graph: Some("urn:x-arq:UnionGraph".into()),
            exclude_graphs: vec!["urn:hidden".into()],
            ..Default::default()
        };
        let data = data(
            "@prefix ex: <http://ex.org/> . GRAPH <urn:hidden> { ex:a ex:p ex:x . } GRAPH <urn:visible> { ex:a ex:p ex:y . }",
            &opts,
        );
        let result = eval(
            &CPath::Pred(id(&data, "p")),
            &data,
            id(&data, "a"),
            false,
            &mut Work::new(&opts, 100),
        )
        .unwrap();
        assert_eq!(result, [id(&data, "y")]);
    }

    #[test]
    fn shared_discovery_observes_cancel_and_absolute_deadline() {
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ValidateOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let data = data("@prefix ex: <http://ex.org/> . ex:a ex:p ex:b .", &opts);
        let path = CPath::Pred(id(&data, "p"));
        let mut work = Work::new(&opts, 100);
        assert_eq!(
            eval(&path, &data, id(&data, "a"), false, &mut work)
                .unwrap()
                .len(),
            1
        );
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            eval(&path, &data, id(&data, "a"), false, &mut work),
            Err(Error::Cancelled)
        ));
        let opts = ValidateOptions {
            deadline: Some(Instant::now() - Duration::from_secs(1)),
            ..Default::default()
        };
        assert!(matches!(
            eval(
                &path,
                &data,
                id(&data, "a"),
                false,
                &mut Work::new(&opts, 100)
            ),
            Err(Error::Timeout)
        ));
    }

    #[test]
    fn inverse_missing_predicate_does_not_reinterpret_local_ids() {
        let opts = ValidateOptions::default();
        let data = data(
            "<http://ex.org/a> <http://ex.org/p> <http://ex.org/b> .",
            &opts,
        );
        let missing = CPath::compile(
            &super::super::PropertyPath::Predicate(NamedNode::new("urn:missing").unwrap()),
            &mut |_| Id::local(99),
        );
        assert!(
            eval(
                &missing,
                &data,
                id(&data, "a"),
                true,
                &mut Work::new(&opts, 100)
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn work_checked_deadline_handles_unrepresentable_timeout() {
        let opts = ValidateOptions {
            timeout: Some(Duration::MAX),
            ..Default::default()
        };
        let work = Work::new(&opts, 10);
        assert_eq!(work.deadline, None);
        assert!(work.check().is_ok());

        let past = Instant::now() - Duration::from_secs(1);
        let opts = ValidateOptions {
            deadline: Some(past),
            timeout: Some(Duration::MAX),
            ..Default::default()
        };
        let work = Work::new(&opts, 10);
        assert_eq!(work.deadline, Some(past));
        assert!(matches!(work.check(), Err(Error::Timeout)));
    }
}
