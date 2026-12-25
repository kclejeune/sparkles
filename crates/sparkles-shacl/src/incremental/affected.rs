//! Bounded affected-target validation over one writer's before/after snapshots.

use super::bounded::{self, Work};
use super::targets::Targets;
use super::{Fallback, Model};
use crate::data::DataGraph;
use crate::validate::{Engine, Sel, validate_selected};
use crate::{Shapes, ValidateOptions, ValidationReport};
use oxrdf::{GraphName, Quad, Term};
use rustc_hash::FxHashSet;
use sparkles_core::error::{Budget, BudgetKind, Error};
use sparkles_core::id::Id;
use sparkles_core::store::Snapshot;
use sparkles_core::validation::graph_readable;
use std::cell::RefCell;
use std::sync::Arc;

/// Discovery allowances shared across shapes, snapshots, paths and fallback targets.
#[derive(Clone, Copy, Debug)]
pub struct AffectedLimits {
    /// Distinct actual target nodes in addition to directly touched nodes.
    pub additional_focus: usize,
    /// Scanned rows, structural/copy work and retained discovery entries.
    /// Analyzer lexical copies charge each 128-byte chunk before allocation. Grants that
    /// limit the graphs charge each graph they are decided for, in each snapshot.
    pub work: u64,
}

impl Default for AffectedLimits {
    fn default() -> Self {
        Self {
            additional_focus: 500,
            work: 100_000,
        }
    }
}

/// The shapes whose targets select `node`, in shape order, as
/// [`shapes_for_node`](crate::shapes_for_node) finds them, with every read counted against
/// `max_work`. A form decides which fields apply with it before the check runs, so a target
/// expression or filter that reads too much is refused there and not evaluated in full.
pub fn shapes_for_node_bounded(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    node: &Term,
    opts: &ValidateOptions,
    max_work: u64,
) -> anyhow::Result<Vec<crate::shapes::ShapeId>> {
    let normalized = deadline_options(opts, std::time::Instant::now());
    let opts = &normalized;
    let mut work = Work::new(opts, max_work);
    let (mut data, ids) = select(snap, opts, shapes, &mut work)?;
    let focus = crate::validate::resolve_focus(&mut data, node, shapes);
    let targets = Targets::new(&data, Engine::new(shapes, &data, ids, opts)?, &work);
    let mut out = Vec::new();
    for (si, shape) in shapes.shapes.iter().enumerate() {
        work.charge()?;
        if !shape.targets.is_empty()
            && !shape.deactivated
            && targets.contains(si, focus, &mut work)?
        {
            out.push(si);
        }
    }
    Ok(out)
}

/// The shapes that would target a new instance of `class`, as
/// [`shapes_for_class`](crate::shapes_for_class) finds them, with the graphs that the
/// grants of `opts` are decided for counted against `max_work`.
pub fn shapes_for_class_bounded(
    snap: &Arc<Snapshot>,
    shapes: &Shapes,
    class: &Term,
    opts: &ValidateOptions,
    max_work: u64,
) -> anyhow::Result<Vec<crate::shapes::ShapeId>> {
    let opts = &deadline_options(opts, std::time::Instant::now());
    let selected = select(snap, opts, shapes, &mut Work::new(opts, max_work))?;
    crate::validate::shapes_for_class_in(selected, shapes, class, opts)
}

/// The data graph of `opts`, whose grants are decided within the allowance.
fn select(
    snap: &Arc<Snapshot>,
    opts: &ValidateOptions,
    shapes: &Shapes,
    work: &mut Work<'_>,
) -> anyhow::Result<(DataGraph, Vec<Id>)> {
    let work = RefCell::new(work);
    DataGraph::selected_charged(
        snap,
        opts,
        shapes,
        || work.borrow().check(),
        |units| work.borrow_mut().charge_units(units),
    )
}

/// Whether the grants of `opts` read the graph id `g`, with or without quads in `snap`.
fn granted(
    snap: &Snapshot,
    opts: &ValidateOptions,
    g: Id,
    work: &mut Work<'_>,
) -> sparkles_core::Result<bool> {
    let Some(access) = opts.graphs.as_deref().filter(|a| !a.reads_all()) else {
        return Ok(true);
    };
    let work = RefCell::new(work);
    graph_readable(
        snap,
        access,
        g,
        || work.borrow().check(),
        |units| work.borrow_mut().charge_units(units),
    )
}

fn deadline_options(opts: &ValidateOptions, start: std::time::Instant) -> ValidateOptions {
    let mut normalized = opts.clone();
    normalized.deadline = crate::validate::normalize_deadline(opts.deadline, opts.timeout, start);
    normalized.timeout = None;
    normalized
}

/// Validate directly touched and potentially affected targets of the changed quads.
/// Snapshots must share one dataset family and the same generation/vocabulary owner,
/// as the base and dry-run view of a writer do. Incomplete admission is an error,
/// never a successful partial conformance report. No write or baseline report is made.
pub fn validate_affected(
    before: &Arc<Snapshot>,
    after: &Arc<Snapshot>,
    shapes: &Shapes,
    changes: &[Quad],
    touched: &[Term],
    opts: &ValidateOptions,
    limits: AffectedLimits,
) -> anyhow::Result<ValidationReport> {
    let normalized = deadline_options(opts, std::time::Instant::now());
    let opts = &normalized;
    if before.dataset_id != after.dataset_id || !Arc::ptr_eq(&before.generation, &after.generation)
    {
        return Err(Error::invalid(
            "affected validation requires one writer generation and dataset family",
        )
        .into());
    }
    let mut work = Work::new(opts, limits.work);
    work.check()?;
    // Admit analysis tables before allocation, then propagate controls through the
    // existing dependency analyzer rather than treating an interrupted plan as global.
    for _ in &shapes.shapes {
        work.charge()?;
    }
    let mut failure = None;
    let model = {
        let mut control = || {
            if failure.is_some() {
                return Err(Fallback::Budget);
            }
            match work.charge() {
                Ok(()) => Ok(()),
                Err(e) => {
                    failure = Some(e);
                    Err(Fallback::Budget)
                }
            }
        };
        Model::new_controlled(shapes, Some(&mut control))
    };
    if let Some(e) = failure {
        return Err(e.into());
    }
    let (mut post, ids) = select(after, opts, shapes, &mut work)?;
    let (pre, pre_ids) = select(before, opts, shapes, &mut work)?;
    let mut triples = bounded::Delta::default();
    for quad in changes {
        work.charge()?;
        let graph = match &quad.graph_name {
            GraphName::DefaultGraph => Some(Id::DEFAULT_GRAPH),
            GraphName::NamedNode(n) => after.lookup_iri(n.as_str()),
            GraphName::BlankNode(b) => after.lookup_term(&Term::BlankNode(b.clone())),
        };
        // `after` knows every name that `before` does, so its selection leaves out each
        // excluded name. A selection leaves out only the unreadable graphs that its snapshot
        // has, so the grants decide a graph that the change creates or empties.
        let Some(graph) = graph.filter(|g| post.sel.accepts(g.0)) else {
            continue;
        };
        if !granted(after, opts, graph, &mut work)? {
            continue;
        }
        let terms = [
            Term::from(quad.subject.clone()),
            Term::NamedNode(quad.predicate.clone()),
            quad.object.clone(),
        ];
        let resolved = terms.each_ref().map(|t| after.lookup_term(t));
        let [Some(s), Some(p), Some(o)] = resolved else {
            continue;
        };
        triples.push([s, p, o], &mut work)?;
    }
    let mut direct = Vec::new();
    let mut direct_seen = FxHashSet::default();
    for term in touched {
        work.charge()?;
        let id = crate::validate::resolve_focus(&mut post, term, shapes);
        if !direct_seen.contains(&id) {
            work.charge()?;
            direct_seen.insert(id);
            direct.push(id);
        }
    }
    let candidates = bounded::candidates(&model, [&post, &pre], triples, &direct, &mut work)?;
    let targets = Targets::new(&post, Engine::new(shapes, &post, ids.clone(), opts)?, &work);
    // a target that reads the data anywhere is compared between the two states
    let earlier = if model.dynamic.is_empty() {
        None
    } else {
        let engine = Engine::new(shapes, &pre, pre_ids, opts)?;
        Some(Targets::new(&pre, engine, &work))
    };
    let mut extra_seen = FxHashSet::default();
    let mut selections = Vec::new();
    for (si, candidate_nodes) in candidates.into_iter().enumerate() {
        work.charge()?;
        if !model.validated(si) {
            selections.push(Sel::Skip);
            continue;
        }
        let mut selected = Vec::new();
        let mut seen = FxHashSet::default();
        let mut admit = |id, work: &mut Work<'_>| {
            if seen.contains(&id) {
                return Ok(());
            }
            if !direct_seen.contains(&id) && !extra_seen.contains(&id) {
                let requested = extra_seen.len().saturating_add(1);
                if requested > limits.additional_focus {
                    return Err(Error::BudgetExceeded(Budget {
                        kind: BudgetKind::ValidationWork,
                        limit: limits.additional_focus as u64,
                        requested: requested as u64,
                    }));
                }
                work.charge()?;
                extra_seen.insert(id);
            }
            work.charge()?;
            seen.insert(id);
            selected.push(id);
            Ok(())
        };
        for &id in &direct {
            if targets.contains(si, id, &mut work)? {
                admit(id, &mut work)?;
            }
        }
        match candidate_nodes {
            Some(nodes) => {
                for id in nodes {
                    if targets.contains(si, id, &mut work)? {
                        admit(id, &mut work)?;
                    }
                }
                if let Some(earlier) = &earlier
                    && model.dynamic.contains(&si)
                {
                    for id in targets.added(earlier, si, &mut work)? {
                        admit(id, &mut work)?;
                    }
                }
            }
            None => targets.visit_all(si, &mut work, &mut admit)?,
        }
        selections.push(Sel::Admitted(selected));
    }
    work.check()?;
    let runs = validate_selected(&mut post, &ids, shapes, opts, &selections, None, None)?;
    let results: Vec<_> = runs.into_iter().flat_map(|r| r.results).collect();
    Ok(ValidationReport {
        conforms: results.is_empty(),
        results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles_core::store::{Store, StoreOptions};
    use std::time::{Duration, Instant};

    #[test]
    fn relative_timeout_is_one_absolute_bound_for_every_engine() {
        let start = Instant::now() - Duration::from_secs(1);
        let opts = ValidateOptions {
            timeout: Some(Duration::from_secs(10)),
            ..Default::default()
        };
        let normalized = deadline_options(&opts, start);
        assert_eq!(normalized.deadline, Some(start + Duration::from_secs(10)));
        assert_eq!(normalized.timeout, None);
        let store = Store::in_memory(StoreOptions::default());
        let shapes = Shapes::parse("", sparkles_core::io::RdfFormat::Turtle, None).unwrap();
        let (data, ids) = DataGraph::new(store.snapshot(), None, &[], &[], &shapes).unwrap();
        for _ in 0..2 {
            let engine = Engine::new(&shapes, &data, ids.clone(), &normalized).unwrap();
            assert_eq!(engine.controls.deadline, normalized.deadline);
        }
        let earlier = start + Duration::from_secs(5);
        let opts = ValidateOptions {
            deadline: Some(earlier),
            ..opts
        };
        assert_eq!(deadline_options(&opts, start).deadline, Some(earlier));
    }

    #[test]
    fn incremental_validation_handles_unrepresentable_timeout() {
        let start = Instant::now();
        let opts = ValidateOptions {
            timeout: Some(Duration::MAX),
            ..Default::default()
        };
        let normalized = deadline_options(&opts, start);
        assert_eq!(normalized.deadline, None);
        assert_eq!(normalized.timeout, None);

        let store = Store::in_memory(StoreOptions::default());
        let shapes = Shapes::parse("", sparkles_core::io::RdfFormat::Turtle, None).unwrap();
        let snap = store.snapshot();

        let node = Term::NamedNode(oxrdf::NamedNode::new("urn:n").unwrap());
        assert!(
            shapes_for_node_bounded(&snap, &shapes, &node, &opts, 100)
                .unwrap()
                .is_empty()
        );
        let report = validate_affected(
            &snap,
            &snap,
            &shapes,
            &[],
            &[],
            &opts,
            AffectedLimits::default(),
        )
        .unwrap();
        assert!(report.conforms);

        let past = start - Duration::from_secs(1);
        let expired = ValidateOptions {
            deadline: Some(past),
            timeout: Some(Duration::MAX),
            ..Default::default()
        };
        assert_eq!(deadline_options(&expired, start).deadline, Some(past));
        let err = validate_affected(
            &snap,
            &snap,
            &shapes,
            &[],
            &[],
            &expired,
            AffectedLimits::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err.downcast_ref::<Error>(), Some(Error::Timeout)),
            "expected timeout error, got {err:?}"
        );
    }
}
