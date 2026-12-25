//! Complete bounded target admission for affected form checks.
//!
//! Membership of a node, an instance or a predicate's subject reads one index range, which
//! the discovery's own visitors charge row by row. A target expression and the filter of
//! `sh:targetWhere` can read anything, so the engine evaluates them with the discovery's
//! allowance as its meter. Either the evaluation finishes and its answer is complete, or it
//! stops with the budget error before it can outgrow the allowance.

use super::bounded::{self, Work};
use crate::data::DataGraph;
use crate::nodeeval::Scope;
use crate::nodeexpr::ExprId;
use crate::shapes::{Candidates, ShapeId, Target};
use crate::validate::{Cx, Engine, Meter};
use rustc_hash::FxHashSet;
use sparkles_core::error::Result;
use sparkles_core::id::{Id, Tag};
use sparkles_core::index::Perm;
use std::rc::Rc;

type ExpressionCache = std::collections::BTreeMap<(ShapeId, ExprId), Rc<FxHashSet<Id>>>;

pub(super) struct Targets<'a> {
    pub(super) data: &'a DataGraph,
    engine: Engine<'a>,
    meter: Meter,
    expressions: std::cell::RefCell<ExpressionCache>,
}

impl<'a> Targets<'a> {
    pub(super) fn new(data: &'a DataGraph, mut engine: Engine<'a>, work: &Work<'_>) -> Self {
        let meter = work.meter();
        engine.metered(meter.clone());
        Self {
            data,
            engine,
            meter,
            expressions: Default::default(),
        }
    }

    /// The nodes a target expression computes, with the shape as its focus node.
    fn expression(
        &self,
        e: ExprId,
        shape: ShapeId,
        work: &mut Work<'_>,
    ) -> anyhow::Result<Rc<FxHashSet<Id>>> {
        work.charge()?;
        if let Some(nodes) = self.expressions.borrow().get(&(shape, e)) {
            return Ok(nodes.clone());
        }
        let nodes = work.metered(&self.meter, || {
            let focus = self.engine.lit_id(&self.engine.shapes.shapes[shape].node);
            self.engine
                .eval(e, focus, &Scope::default(), &mut Cx::default())
        })?;
        let mut set = FxHashSet::default();
        for n in nodes {
            work.charge()?;
            set.insert(n);
        }
        let set = Rc::new(set);
        self.expressions
            .borrow_mut()
            .insert((shape, e), set.clone());
        Ok(set)
    }

    fn conforms(&self, shape: ShapeId, node: Id, work: &mut Work<'_>) -> anyhow::Result<bool> {
        work.metered(&self.meter, || {
            self.engine.conforms(shape, node, &mut Cx::default())
        })
    }

    fn where_candidates(&self, shape: ShapeId, work: &mut Work<'_>) -> anyhow::Result<Vec<Id>> {
        Ok(match self.engine.shapes.candidates(shape) {
            Candidates::All => bounded::project(self.data, Perm::Spo, &[], &[0, 2], work)?,
            Candidates::Instances(c) => bounded::instances(self.data, self.engine.id(c), work)?,
            Candidates::Terms(terms) => {
                let mut out = Vec::new();
                for t in terms {
                    work.charge()?;
                    let n = self.engine.id(t);
                    if self.is_node(n, work)? {
                        out.push(n);
                    }
                }
                out
            }
            Candidates::SubjectsOf(p) => match self.data.snap.lookup_iri(p.as_str()) {
                Some(p) => bounded::project(self.data, Perm::Pso, &[p.0], &[1], work)?,
                None => Vec::new(),
            },
            Candidates::ObjectsOf(p) => match self.data.snap.lookup_iri(p.as_str()) {
                Some(p) => bounded::project(self.data, Perm::Pos, &[p.0], &[1], work)?,
                None => Vec::new(),
            },
        })
    }

    fn is_node(&self, node: Id, work: &mut Work<'_>) -> anyhow::Result<bool> {
        if matches!(node.tag(), Tag::Local | Tag::Undef) {
            return Ok(false);
        }
        Ok(bounded::exists(self.data, Perm::Spo, &[node.0], work)?
            || bounded::exists(self.data, Perm::Osp, &[node.0], work)?)
    }

    pub(super) fn contains(
        &self,
        shape: ShapeId,
        focus: Id,
        work: &mut Work<'_>,
    ) -> anyhow::Result<bool> {
        for target in &self.engine.shapes.shapes[shape].targets {
            work.charge()?;
            let hit = match *target {
                Target::Node(t) => focus == self.engine.id(t),
                Target::Class(c) => {
                    bounded::class_member(self.data, focus, self.engine.id(c), work)?
                }
                Target::SubjectsOf(p) => {
                    bounded::exists(self.data, Perm::Spo, &[focus.0, self.engine.id(p).0], work)?
                }
                Target::ObjectsOf(p) => {
                    bounded::exists(self.data, Perm::Pos, &[self.engine.id(p).0, focus.0], work)?
                }
                Target::Expr(e) => self.expression(e, shape, work)?.contains(&focus),
                Target::Where(w) => {
                    let narrowed = !matches!(
                        self.engine.shapes.candidates(w),
                        Candidates::All | Candidates::Terms(_)
                    );
                    (narrowed || self.is_node(focus, work)?) && self.conforms(w, focus, work)?
                }
            };
            if hit {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn visit_all<'w>(
        &self,
        shape: ShapeId,
        work: &mut Work<'w>,
        emit: &mut dyn FnMut(Id, &mut Work<'w>) -> Result<()>,
    ) -> anyhow::Result<()> {
        for target in &self.engine.shapes.shapes[shape].targets {
            work.charge()?;
            match *target {
                Target::Node(t) => emit(self.engine.id(t), work)?,
                Target::Class(c) => {
                    bounded::instances_visit(self.data, self.engine.id(c), work, emit)?
                }
                Target::SubjectsOf(p) => bounded::project_visit(
                    self.data,
                    Perm::Pso,
                    &[self.engine.id(p).0],
                    &[1],
                    work,
                    emit,
                )?,
                Target::ObjectsOf(p) => bounded::project_visit(
                    self.data,
                    Perm::Pos,
                    &[self.engine.id(p).0],
                    &[1],
                    work,
                    emit,
                )?,
                Target::Expr(e) => {
                    for &n in self.expression(e, shape, work)?.iter() {
                        emit(n, work)?;
                    }
                }
                Target::Where(w) => {
                    for n in self.where_candidates(w, work)? {
                        work.charge()?;
                        if self.conforms(w, n, work)? {
                            emit(n, work)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The targets of a shape that `before` does not select for it: the ones a change adds.
    /// A term that one state holds and the other computes has two ids, so such ids are
    /// compared by term.
    pub(super) fn added(
        &self,
        before: &Targets<'_>,
        shape: ShapeId,
        work: &mut Work<'_>,
    ) -> anyhow::Result<Vec<Id>> {
        let mut known = FxHashSet::default();
        let mut computed = FxHashSet::default();
        before.visit_all(shape, work, &mut |n, work| {
            work.charge()?;
            if n.tag() == Tag::Local {
                computed.extend(before.data.term(n));
            } else {
                known.insert(n);
            }
            Ok(())
        })?;
        let mut out = Vec::new();
        self.visit_all(shape, work, &mut |n, work| {
            work.charge()?;
            let held = (n.tag() != Tag::Local && known.contains(&n))
                || (!computed.is_empty()
                    && self.data.term(n).is_some_and(|t| computed.contains(&t)));
            if !held {
                out.push(n);
            }
            Ok(())
        })?;
        Ok(out)
    }
}
