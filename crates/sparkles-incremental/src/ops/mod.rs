//! The incremental operators of spec F13 §3.2, one file per operator.
//!
//! Every operator has two entry points. `init` evaluates the operator at the pass's new
//! snapshot from scratch, fills its state and returns its whole output. `delta` returns
//! the change of its output from the change of its inputs, reading the snapshots before
//! and after the commit, and updates its state. Rows are aligned to the node's schema.

pub mod bgp;
mod blocks;
#[cfg(test)]
mod cancel_tests;
pub mod distinct;
pub mod exists;
pub mod first;
pub mod group;
pub mod join;
pub mod linear;
pub mod matching;
pub(crate) mod moves;
pub mod path;
pub mod recompute;
mod slab;
pub use slab::RowSlab;
pub(crate) use slab::replacement_bytes;
pub mod template;
pub mod window;

use super::pass::Pass;
use super::persist::{Reader, Writer};
use super::prov::{self, AChanges, AnnMap, Provenance};
use super::zset::{Changes, Row, consolidate};

use sparkles_core::error::Result;
use sparkles_core::id::Id;
use std::convert::Infallible;
use std::sync::{Arc, Weak};

pub use sparkles_core::view_contract::{Mode, PlanNode};

#[derive(Clone, Debug)]
pub struct Node {
    pub op: Op,
    /// the circuit variables of the node's rows, in order
    pub schema: Vec<u32>,
    /// the variables bound in every row
    pub certain: Vec<u32>,
}

#[derive(Clone, Debug)]
pub enum Op {
    Bgp(Box<bgp::Bgp>),
    Filter(Box<linear::Filter>),
    Extend(Box<linear::Extend>),
    Project(Box<linear::Project>),
    Union(Box<linear::Union>),
    Values(Box<linear::Values>),
    Join(Box<join::Join>),
    Match(Box<matching::MatchOp>),
    Distinct(Box<distinct::Distinct>),
    Exists(Box<exists::ExistsOp>),
    Group(Box<group::Group>),
    Recompute(Box<recompute::Recompute>),
    Template(Box<template::Template>),
    Path(Box<path::PathOp>),
    Window(Box<window::Window>),
    First(Box<first::First>),
}

impl Node {
    pub fn init(&mut self, p: &mut Pass) -> Result<Changes> {
        p.check_control()?;
        let schema = self.schema.clone();
        match &mut self.op {
            Op::Bgp(o) => o.init(p, &schema),
            Op::Filter(o) => o.init(p),
            Op::Extend(o) => o.init(p),
            Op::Project(o) => o.init(p),
            Op::Union(o) => o.init(p),
            Op::Values(o) => o.init(p),
            Op::Join(o) => o.init(p),
            Op::Match(o) => o.init(p),
            Op::Distinct(o) => o.init(p),
            Op::Exists(o) => o.init(p),
            Op::Group(o) => o.init(p),
            Op::Recompute(o) => o.init(p, &schema),
            Op::Template(o) => o.init(p),
            Op::Path(o) => o.init(p, &schema),
            Op::Window(o) => o.init(p),
            Op::First(o) => o.init(p),
        }
    }

    pub fn delta(&mut self, p: &mut Pass) -> Result<Changes> {
        p.check_control()?;
        let schema = self.schema.clone();
        match &mut self.op {
            Op::Bgp(o) => o.delta(p),
            Op::Filter(o) => o.delta(p),
            Op::Extend(o) => o.delta(p),
            Op::Project(o) => o.delta(p),
            Op::Union(o) => o.delta(p),
            Op::Values(_) => Ok(Vec::new()),
            Op::Join(o) => o.delta(p),
            Op::Match(o) => o.delta(p),
            Op::Distinct(o) => o.delta(p),
            Op::Exists(o) => o.delta(p),
            Op::Group(o) => o.delta(p),
            Op::Recompute(o) => o.delta(p, &schema),
            Op::Template(o) => o.delta(p),
            Op::Path(o) => o.delta(p, &schema),
            Op::Window(o) => o.delta(p),
            Op::First(o) => o.delta(p),
        }
    }

    /// [`init`](Self::init) with annotations (spec F13 §5): the rows with their
    /// weights and the annotations of the circuit's provenance setting.
    pub fn init_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        p.check_control()?;
        let schema = self.schema.clone();
        match &mut self.op {
            Op::Bgp(o) => o.init_annotated(p, &schema),
            Op::Filter(o) => o.init_a(p),
            Op::Extend(o) => o.init_a(p),
            Op::Project(o) => o.init_a(p),
            Op::Union(o) => o.init_a(p),
            Op::Values(o) => o.init_a(p),
            Op::Join(o) => o.init_a(p),
            Op::Match(o) => o.init_a(p),
            Op::Distinct(o) => o.init_a(p),
            Op::Exists(o) => o.init_a(p),
            Op::Group(o) => o.init_a(p),
            Op::Recompute(o) => o.init_a(p, &schema),
            Op::Template(o) => o.init_a(p),
            Op::Path(o) => o.init_a(p, &schema),
            Op::Window(o) => o.init_a(p),
            Op::First(o) => o.init_a(p),
        }
    }

    /// [`delta`](Self::delta) with annotations: each change carries the change of its
    /// row's annotation, and a change may move the annotation alone.
    pub fn delta_a(&mut self, p: &mut Pass) -> Result<AChanges> {
        p.check_control()?;
        let schema = self.schema.clone();
        match &mut self.op {
            Op::Bgp(o) => o.delta_a(p),
            Op::Filter(o) => o.delta_a(p),
            Op::Extend(o) => o.delta_a(p),
            Op::Project(o) => o.delta_a(p),
            Op::Union(o) => o.delta_a(p),
            Op::Values(_) => Ok(Vec::new()),
            Op::Join(o) => o.delta_a(p),
            Op::Match(o) => o.delta_a(p),
            Op::Distinct(o) => o.delta_a(p),
            Op::Exists(o) => o.delta_a(p),
            Op::Group(o) => o.delta_a(p),
            Op::Recompute(o) => o.delta_a(p, &schema),
            Op::Template(o) => o.delta_a(p),
            Op::Path(o) => o.delta_a(p, &schema),
            Op::Window(o) => o.delta_a(p),
            Op::First(o) => o.delta_a(p),
        }
    }

    /// Give the node and its children the state of annotation `mode`. Negating
    /// operators and implicit groups are numbered in preorder from `next`, which names
    /// their conditions ([`prov::Absence`]).
    pub fn enable_prov(&mut self, mode: Provenance, next: &mut u32) {
        match &mut self.op {
            Op::Join(o) => o.enable_prov(mode),
            Op::Path(o) => o.enable_prov(mode),
            Op::Exists(o) => o.enable_prov(mode),
            Op::Window(o) => o.prov = mode,
            Op::First(o) => o.enable_prov(mode),
            Op::Match(o) if mode.is_none() => o.enable_prov(mode, u32::MAX),
            Op::Group(o) if mode.is_none() => o.enable_prov(mode, u32::MAX),
            Op::Match(o) => {
                o.enable_prov(mode, *next);
                *next += 1;
            }
            Op::Group(o) if o.implicit => {
                o.enable_prov(mode, *next);
                *next += 1;
            }
            Op::Group(o) => o.enable_prov(mode, u32::MAX),
            _ => {}
        }
        for c in self.children_mut() {
            c.enable_prov(mode, next);
        }
    }

    /// The negative conditions of the node and its children: each number with the
    /// operator and the pattern that must have no match.
    pub fn conditions(&self, vars: &[String], out: &mut Vec<(u32, String)>) {
        match &self.op {
            Op::Match(o) if o.cond != u32::MAX => {
                let cols: Vec<u32> = if o.expr.is_some() {
                    o.left.schema.clone()
                } else {
                    o.m.shared.iter().map(|&(i, _)| o.left.schema[i]).collect()
                };
                let names: Vec<String> = cols
                    .iter()
                    .map(|&v| format!("?{}", vars[v as usize]))
                    .collect();
                let filter = o
                    .expr
                    .as_ref()
                    .map_or(String::new(), |e| format!(" FILTER {e}"));
                out.push((
                    o.cond,
                    format!(
                        "{} on [{}]: {}{filter}",
                        o.mode.name(),
                        names.join(" "),
                        describe(&o.right, vars)
                    ),
                ));
            }
            Op::Group(o) if o.cond != u32::MAX => out.push((
                o.cond,
                format!("Group without rows: {}", describe(&o.inner, vars)),
            )),
            _ => {}
        }
        for c in self.children() {
            c.conditions(vars, out);
        }
    }

    /// The patterns of the node and its children, for resolving fact keys.
    pub fn bgps(&self) -> Vec<&bgp::Bgp> {
        let mut out = Vec::new();
        if let Op::Bgp(b) = &self.op {
            out.push(&**b);
        }
        if let Op::Path(o) = &self.op {
            out.extend(o.bgps());
        }
        for c in self.children() {
            out.extend(c.bgps());
        }
        out
    }

    /// The children of the node.
    pub fn children(&self) -> Vec<&Node> {
        match &self.op {
            Op::Bgp(_) | Op::Values(_) | Op::Recompute(_) | Op::Path(_) => vec![],
            Op::Filter(o) => vec![&o.inner],
            Op::Extend(o) => vec![&o.inner],
            Op::Project(o) => vec![&o.inner],
            Op::Union(o) => vec![&o.left, &o.right],
            Op::Join(o) => vec![&o.left, &o.right],
            Op::Match(o) => vec![&o.left, &o.right],
            Op::Distinct(o) => vec![&o.inner],
            Op::Exists(o) => vec![&o.inner],
            Op::Group(o) => vec![&o.inner],
            Op::Template(o) => vec![&o.inner],
            Op::Window(o) => vec![&o.inner],
            Op::First(o) => vec![&o.inner],
        }
    }

    fn child_slots(&mut self) -> [Option<&mut Node>; 2] {
        match &mut self.op {
            Op::Bgp(_) | Op::Values(_) | Op::Recompute(_) | Op::Path(_) => [None, None],
            Op::Filter(o) => [Some(&mut o.inner), None],
            Op::Extend(o) => [Some(&mut o.inner), None],
            Op::Project(o) => [Some(&mut o.inner), None],
            Op::Union(o) => [Some(&mut o.left), Some(&mut o.right)],
            Op::Join(o) => [Some(&mut o.left), Some(&mut o.right)],
            Op::Match(o) => [Some(&mut o.left), Some(&mut o.right)],
            Op::Distinct(o) => [Some(&mut o.inner), None],
            Op::Exists(o) => [Some(&mut o.inner), None],
            Op::Group(o) => [Some(&mut o.inner), None],
            Op::Template(o) => [Some(&mut o.inner), None],
            Op::Window(o) => [Some(&mut o.inner), None],
            Op::First(o) => [Some(&mut o.inner), None],
        }
    }

    pub(crate) fn children_mut(&mut self) -> Vec<&mut Node> {
        self.child_slots().into_iter().flatten().collect()
    }

    /// The approximate memory of the node's state and its children's.
    pub fn bytes(&self) -> u64 {
        self.bytes_checked(&mut || Ok::<(), Infallible>(()))
            .unwrap()
    }

    /// Account for operator state, checking read controls at each operator.
    pub(super) fn bytes_checked<E>(
        &self,
        check: &mut impl FnMut() -> std::result::Result<(), E>,
    ) -> std::result::Result<u64, E> {
        check()?;
        let own = match &self.op {
            Op::Join(o) => o.bytes(),
            Op::Match(o) => o.bytes(),
            Op::Distinct(o) => o.bytes(),
            Op::Exists(o) => o.bytes(),
            Op::Group(o) => o.bytes(),
            Op::Recompute(o) => o.bytes(self.schema.len()),
            Op::Template(o) => o.bytes(),
            Op::Path(o) => o.bytes(),
            Op::Window(o) => o.bytes(),
            Op::First(o) => o.bytes(),
            _ => 0,
        };
        self.children()
            .into_iter()
            .try_fold(own, |bytes, c| Ok(bytes + c.bytes_checked(check)?))
    }

    /// Whether this node and every child keep no operator state across passes.
    pub fn is_stateless(&self) -> bool {
        match &self.op {
            Op::Bgp(_)
            | Op::Filter(_)
            | Op::Extend(_)
            | Op::Project(_)
            | Op::Union(_)
            | Op::Values(_) => self.children().iter().all(|c| c.is_stateless()),
            Op::Join(_)
            | Op::Match(_)
            | Op::Distinct(_)
            | Op::Exists(_)
            | Op::Group(_)
            | Op::Recompute(_)
            | Op::Template(_)
            | Op::Path(_)
            | Op::Window(_)
            | Op::First(_) => false,
        }
    }

    /// Free all operator state in this node and its children while keeping the compiled
    /// plan structure intact for a future build.
    pub fn clear(&mut self) {
        match &mut self.op {
            Op::Join(o) => o.clear(),
            Op::Match(o) => o.clear(),
            Op::Distinct(o) => o.clear(),
            Op::Exists(o) => o.clear(),
            Op::Group(o) => o.clear(),
            Op::Recompute(o) => o.clear(),
            Op::Template(o) => o.clear(),
            Op::Path(o) => o.clear(),
            Op::Window(o) => o.clear(),
            Op::First(o) => o.clear(),
            _ => {}
        }
        for c in self.children_mut() {
            c.clear();
        }
    }

    /// The node's whole output after the latest pass, from the state of an operator that
    /// keeps it, or `None` when no such state gives it. The rows have the ids and values
    /// that the node emitted.
    pub fn state_rows(&self, p: &mut Pass) -> Result<Option<Changes>> {
        let width = self.schema.len();
        let mut lease = p.scratch_lease();
        let mut out = Changes::new();
        let mut push = |p: &Pass, r: Row, w: i64| -> Result<()> {
            p.tick()?;
            p.preadmit_changes_push(&out, width, &mut lease)?;
            out.push((r, w));
            Ok(())
        };
        match &self.op {
            Op::Distinct(o) => {
                for (r, w) in o.weights.iter() {
                    if w > 0 {
                        push(p, r.into(), 1)?;
                    }
                }
            }
            Op::Group(o) => {
                for r in o.rows() {
                    push(p, r.clone(), 1)?;
                }
            }
            Op::Recompute(o) => {
                for (r, w) in o.rows() {
                    push(p, r.clone(), w)?;
                }
            }
            Op::First(o) => o.rows(p, &mut |r, w| push(p, r, w))?,
            Op::Filter(o) => {
                let rows = o.inner.state_rows(p)?;
                return rows.map(|c| o.apply(p, c)).transpose();
            }
            Op::Extend(o) => {
                let rows = o.inner.state_rows(p)?;
                return rows.map(|c| o.apply(p, c)).transpose();
            }
            Op::Project(o) => {
                let rows = o.inner.state_rows(p)?;
                return Ok(rows.map(|c| consolidate(o.apply(c))));
            }
            _ => return Ok(None),
        }
        p.push_output_lease(lease);
        Ok(Some(out))
    }

    /// Whether the query engine's evaluation of the pattern that compiled to this node
    /// gives rows with the ids the node emits. A sample, a concatenation and the order
    /// of equal extremes follow the order of evaluation, and a sum of floating-point
    /// numbers depends on it, so an aggregate other than a count may differ. A window
    /// inside the pattern may break ties another way.
    pub fn engine_gives_ids(&self) -> bool {
        let own = match &self.op {
            Op::Group(o) => o
                .aggs
                .iter()
                .all(|a| matches!(a.kind, group::AggKind::CountAll | group::AggKind::Count)),
            Op::Window(_) | Op::First(_) | Op::Template(_) => false,
            _ => true,
        };
        own && self.children().iter().all(|c| c.engine_gives_ids())
    }

    /// Write the state of the node and its children, depth first.
    pub fn save(&self, w: &mut Writer) -> Result<()> {
        match &self.op {
            Op::Join(o) => o.save(w)?,
            Op::Match(o) => o.save(w)?,
            Op::Distinct(o) => o.save(w)?,
            Op::Exists(o) => o.save(w)?,
            Op::Group(o) => o.save(w)?,
            Op::Recompute(o) => o.save(w)?,
            Op::Template(o) => o.save(w)?,
            Op::Path(o) => o.save(w)?,
            Op::Window(o) => o.save(w)?,
            Op::First(o) => o.save(w)?,
            _ => {}
        }
        for c in self.children() {
            c.save(w)?;
        }
        Ok(())
    }

    /// Read what [`save`](Self::save) wrote.
    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        match &mut self.op {
            Op::Join(o) => o.load(r)?,
            Op::Match(o) => o.load(r)?,
            Op::Distinct(o) => o.load(r)?,
            Op::Exists(o) => o.load(r)?,
            Op::Group(o) => o.load(r)?,
            Op::Recompute(o) => o.load(r)?,
            Op::Template(o) => o.load(r)?,
            Op::Path(o) => o.load(r)?,
            Op::Window(o) => o.load(r)?,
            Op::First(o) => o.load(r)?,
            _ => {}
        }
        for c in self.children_mut() {
            c.load(r)?;
        }
        Ok(())
    }

    pub(crate) fn depends_on_default_existence(&self) -> bool {
        matches!(&self.op, Op::Path(o) if o.depends_on_default_existence())
            || matches!(&self.op, Op::Recompute(o) if o.depends_on_default_existence())
            || self
                .children()
                .iter()
                .any(|c| c.depends_on_default_existence())
    }

    pub(crate) fn finish_paths(&mut self, commit: bool, budget: &super::budget::BudgetHandle) {
        if let Op::Path(path) = &mut self.op {
            path.finish_delta(commit, budget);
        }
        for child in self.child_slots().into_iter().flatten() {
            child.finish_paths(commit, budget);
        }
    }

    /// Whether the node or a node under it is a fixed-point operator, whose state
    /// needs format 2 of a view's checkpoint (spec F13 §8.4).
    pub fn has_fixpoint(&self) -> bool {
        matches!(self.op, Op::Path(_)) || self.children().iter().any(|c| c.has_fixpoint())
    }

    /// Whether the node or a node under it is a `recompute` node.
    pub fn has_recompute(&self) -> bool {
        matches!(self.op, Op::Recompute(_)) || self.children().iter().any(|c| c.has_recompute())
    }

    pub fn plan(&self, vars: &[String]) -> PlanNode {
        let names = |s: &[u32]| s.iter().map(|&v| vars[v as usize].clone()).collect();
        let (operator, detail, mode) = match &self.op {
            Op::Bgp(o) => ("BGP", Some(o.describe()), Mode::Incremental),
            Op::Filter(o) => ("Filter", Some(o.expr.to_string()), Mode::Incremental),
            Op::Extend(o) => (
                "Extend",
                Some(format!("?{} = {}", vars[o.var as usize], o.expr)),
                Mode::Incremental,
            ),
            Op::Project(_) => ("Project", None, Mode::Incremental),
            Op::Union(_) => ("Union", None, Mode::Incremental),
            Op::Values(o) => (
                "Values",
                Some(format!("{} rows", o.rows.len())),
                Mode::Incremental,
            ),
            Op::Join(_) => ("Join", None, Mode::Incremental),
            Op::Match(o) => (
                o.mode.name(),
                o.expr.as_ref().map(|e| e.to_string()),
                Mode::Incremental,
            ),
            Op::Distinct(_) => ("Distinct", None, Mode::Incremental),
            Op::Exists(o) => (
                "ExistsFilter",
                Some(format!(
                    "{}{}",
                    o.expr,
                    if o.scoped() {
                        ""
                    } else {
                        " (every row on a change)"
                    }
                )),
                Mode::Incremental,
            ),
            Op::Group(o) => ("Group", Some(o.describe(vars)), Mode::Incremental),
            Op::Recompute(o) => ("Recompute", Some(o.reason.clone()), Mode::Recompute),
            Op::Template(_) => ("Template", None, Mode::Incremental),
            Op::Path(o) => ("FixedPoint", Some(o.describe()), Mode::Incremental),
            Op::Window(o) => ("Window", Some(o.describe(vars)), Mode::Incremental),
            Op::First(o) => ("OrderedDistinct", Some(o.describe(vars)), Mode::Incremental),
        };
        PlanNode {
            operator: operator.to_string(),
            mode,
            vars: names(&self.schema),
            detail,
            children: self.children().iter().map(|c| c.plan(vars)).collect(),
        }
    }

    /// The rows of a SELECT whose order the node maintains, with the projection that
    /// drops the window's key columns: the window at the node or under a projection, or
    /// a query that is evaluated again and keeps its answer's order.
    pub fn ordered(&self) -> Option<Ordered<'_>> {
        if let Op::Recompute(r) = &self.op {
            return r.ordered.then_some(Ordered::Recompute(r));
        }
        let (w, cols) = self.result_window()?;
        w.positions.then_some(Ordered::Window(w, cols))
    }

    /// Drop the moves of the latest pass and return whether there were any.
    pub(crate) fn clear_moves(&mut self) -> bool {
        match &mut self.op {
            Op::Recompute(r) => r.moves.take().is_some(),
            _ => self
                .result_window_mut()
                .is_some_and(|w| w.moves.take().is_some()),
        }
    }

    /// The window that orders the node's rows: the node itself, or the window under a
    /// projection that drops the window's key columns.
    pub fn result_window(&self) -> Option<(&window::Window, Option<&[Option<usize>]>)> {
        match &self.op {
            Op::Window(w) => Some((w, None)),
            Op::Project(p) => match &p.inner.op {
                Op::Window(w) => Some((w, Some(&p.cols))),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn result_window_mut(&mut self) -> Option<&mut window::Window> {
        match &mut self.op {
            Op::Window(w) => Some(w),
            Op::Project(p) => match &mut p.inner.op {
                Op::Window(w) => Some(w),
                _ => None,
            },
            _ => None,
        }
    }

    /// The node's state as a `Bgp`, when it is one (a probe side of a join).
    pub fn as_bgp(&self) -> Option<&bgp::Bgp> {
        match &self.op {
            Op::Bgp(b) => Some(b),
            _ => None,
        }
    }
}

/// The ordered rows at the root of a circuit.
#[derive(Clone, Copy)]
pub enum Ordered<'a> {
    Window(&'a window::Window, Option<&'a [Option<usize>]>),
    Recompute(&'a recompute::Recompute),
}

impl<'a> Ordered<'a> {
    /// The columns of the result among those of the rows, or `None` for all of them.
    pub fn cols(self) -> Option<&'a [Option<usize>]> {
        match self {
            Ordered::Window(_, cols) => cols,
            Ordered::Recompute(_) => None,
        }
    }

    /// The number of runs of rows.
    pub fn row_count(self) -> usize {
        match self {
            Ordered::Window(w, _) => w.row_count(),
            Ordered::Recompute(r) => r.sequence().len(),
        }
    }

    /// The moves of the latest pass that reached the rows.
    pub fn moves(self) -> Option<&'a window::Moves> {
        match self {
            Ordered::Window(w, _) => w.moves.as_ref(),
            Ordered::Recompute(r) => r.moves.as_ref(),
        }
    }

    /// The moves of the latest pass when a window made them, whose runs are the copies
    /// of one kept row each, so that a row which stays keeps its run.
    pub fn window_moves(self) -> Option<&'a window::Moves> {
        match self {
            Ordered::Window(w, _) => w.moves.as_ref(),
            Ordered::Recompute(_) => None,
        }
    }

    /// Visit the rows from position `pos` on, at which a run starts, while `f` returns
    /// `true`. `place` is where an earlier visit of the same rows started, which a later
    /// one continues from.
    pub fn for_rows_from(
        self,
        pos: u64,
        place: &std::cell::Cell<(usize, u64)>,
        mut f: impl FnMut(&Row, i64) -> bool,
    ) {
        match self {
            Ordered::Window(w, _) => w.for_rows_from(pos, f),
            Ordered::Recompute(r) => {
                let rows = r.sequence();
                let (mut i, mut at) = place.get();
                if at > pos {
                    (i, at) = (0, 0);
                }
                while at < pos && i < rows.len() {
                    at += rows[i].1;
                    i += 1;
                }
                place.set((i, at));
                let _ = rows[i..]
                    .iter()
                    .try_for_each(|(row, n)| f(row, *n as i64).then_some(()));
            }
        }
    }

    /// Visit the rows in order with their copies.
    pub fn for_each_row<E>(
        self,
        f: impl FnMut(&Row, i64) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        self.for_each_row_checked(|| Ok(()), f)
    }

    /// The same, calling `check` every so many rows.
    pub fn for_each_row_checked<E>(
        self,
        mut check: impl FnMut() -> std::result::Result<(), E>,
        mut f: impl FnMut(&Row, i64) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        match self {
            Ordered::Window(w, _) => w.for_each_row_checked(check, f),
            Ordered::Recompute(r) => {
                for (i, (row, n)) in r.sequence().iter().enumerate() {
                    if i.is_multiple_of(256) {
                        check()?;
                    }
                    f(row, *n as i64)?;
                }
                Ok(())
            }
        }
    }
}

/// How the rows of two inputs combine: SPARQL's compatible mappings and their merge.
#[derive(Clone, Debug)]
pub struct Merge {
    /// the output schema: the left's variables, then the right's others
    pub out: Vec<u32>,
    /// for each output column, its position on the left and on the right
    pub take: Vec<(Option<usize>, Option<usize>)>,
    /// the positions of the shared variables on the left and the right
    pub shared: Vec<(usize, usize)>,
    /// the shared variables bound in every row of both sides: the join key
    pub key: Vec<(usize, usize)>,
}

impl Merge {
    pub fn new(l: &Node, r: &Node) -> Merge {
        let mut out = l.schema.clone();
        for v in &r.schema {
            if !out.contains(v) {
                out.push(*v);
            }
        }
        let pos = |s: &[u32], v: u32| s.iter().position(|&x| x == v);
        let take = out
            .iter()
            .map(|&v| (pos(&l.schema, v), pos(&r.schema, v)))
            .collect();
        let mut shared = Vec::new();
        let mut key = Vec::new();
        for (i, &v) in l.schema.iter().enumerate() {
            if let Some(j) = pos(&r.schema, v) {
                shared.push((i, j));
                if l.certain.contains(&v) && r.certain.contains(&v) {
                    key.push((i, j));
                }
            }
        }
        Merge {
            out,
            take,
            shared,
            key,
        }
    }

    pub fn compatible(&self, a: &[Id], b: &[Id]) -> bool {
        self.shared
            .iter()
            .all(|&(i, j)| a[i].is_undef() || b[j].is_undef() || a[i] == b[j])
    }

    /// Whether the rows share a variable bound in both (MINUS removes only those).
    pub fn overlap(&self, a: &[Id], b: &[Id]) -> bool {
        self.shared
            .iter()
            .any(|&(i, j)| !a[i].is_undef() && !b[j].is_undef())
    }

    pub fn merge(&self, a: &[Id], b: &[Id]) -> Row {
        self.take
            .iter()
            .map(|&(i, j)| {
                let x = i.map_or(Id::UNDEF, |i| a[i]);
                if x.is_undef() {
                    j.map_or(Id::UNDEF, |j| b[j])
                } else {
                    x
                }
            })
            .collect()
    }

    /// A left row with the right's other variables unbound.
    pub fn pad_left(&self, a: &[Id]) -> Row {
        self.take
            .iter()
            .map(|&(i, _)| i.map_or(Id::UNDEF, |i| a[i]))
            .collect()
    }

    pub fn key_left(&self, a: &[Id]) -> Row {
        self.key.iter().map(|&(i, _)| a[i]).collect()
    }

    pub fn key_right(&self, b: &[Id]) -> Row {
        self.key.iter().map(|&(_, j)| b[j]).collect()
    }

    /// The right's positions bound by a left row, for probing the right.
    pub fn seed_right(&self, a: &[Id]) -> Vec<(usize, Id)> {
        self.shared
            .iter()
            .filter(|&&(i, _)| !a[i].is_undef())
            .map(|&(i, j)| (j, a[i]))
            .collect()
    }

    /// The left's positions bound by a right row, for probing the left.
    pub fn seed_left(&self, b: &[Id]) -> Vec<(usize, Id)> {
        self.shared
            .iter()
            .filter(|&&(_, j)| !b[j].is_undef())
            .map(|&(i, j)| (i, b[j]))
            .collect()
    }
}

/// Intern identical arrangement snapshots at the same committed frontier.
/// Each subscriber admits the full allocation and detaches on its first
/// change. Weak entries last one round and do not pin a retired view.
#[derive(Default)]
pub(crate) struct ArrangementPool {
    entries: rustc_hash::FxHashMap<(u64, u64), Weak<RowSlab<i64>>>,
}

impl ArrangementPool {
    fn intern(&mut self, generation: u64, arr: &mut Arrangement) {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        let slab = &arr.0;
        // Bound both the comparison under the round lock and the cost
        // of detaching an arrangement whose input changes frequently.
        if slab.is_empty() || arr.bytes() > 1024 * 1024 {
            return;
        }
        slab.width.hash(&mut h);
        slab.key.hash(&mut h);
        for (row, w) in slab.iter() {
            if row
                .iter()
                .any(|id| id.tag() == sparkles_core::id::Tag::Local)
            {
                return;
            }
            row.hash(&mut h);
            w.hash(&mut h);
        }
        let key = (generation, h.finish());
        if let Some(other) = self.entries.get(&key).and_then(Weak::upgrade) {
            // Preserve probe and checkpoint order even under a hash collision.
            if slab.width == other.width
                && slab.key == other.key
                && slab.key.as_ref().map(Vec::capacity) == other.key.as_ref().map(Vec::capacity)
                && slab.bytes() == other.bytes()
                && slab.iter().eq(other.iter())
            {
                arr.0 = other;
            }
        } else if self.entries.len() < 64 {
            self.entries.insert(key, Arc::downgrade(slab));
        }
    }

    pub(crate) fn share(&mut self, generation: u64, n: &mut Node) {
        if let Op::Join(j) = &mut n.op {
            if let Some(a) = &mut j.larr {
                self.intern(generation, a);
            }
            if let Some(a) = &mut j.rarr {
                self.intern(generation, a);
            }
        }
        if let Op::Match(m) = &mut n.op
            && let Some(a) = &mut m.rarr
        {
            self.intern(generation, a);
        }
        for child in n.children_mut() {
            self.share(generation, child);
        }
    }
}

/// Additional state for absorbing a change. The retained map already
/// owns its current table and existing keys. A new key clones the row
/// and may require a complete replacement table while the old one lives.
pub(crate) fn annotation_growth(state: &AnnMap, row: &[Id], change: &prov::Ann) -> u64 {
    annotation_growth_for(state, row, change, false, usize::MAX)
}

pub(super) fn annotation_growth_for(
    state: &AnnMap,
    row: &[Id],
    change: &prov::Ann,
    compact: bool,
    max: usize,
) -> u64 {
    let old = state.get(row);
    let payload = match change {
        prov::Ann::Why(delta) => change.bytes() + delta.support_growth(old, compact, max),
        prov::Ann::Lineage(delta) => {
            let bytes = change.bytes().max(delta.fresh_bytes());
            if let Some(prov::Ann::Lineage(old)) = old {
                return bytes.max(old.growth(delta, compact));
            }
            bytes
        }
        prov::Ann::Count(_) => change.bytes(),
    };
    if change.is_zero() || old.is_some() {
        return payload;
    }
    let table = if state.len() == state.capacity() {
        slab::replacement_bytes::<(Row, prov::Ann)>(state.capacity(), state.allocation_size())
    } else {
        0
    };
    payload + std::mem::size_of_val(row) as u64 + table as u64
}

/// Rows with their weights, indexed by a key of some of their columns (spec F13 §3.5).
#[derive(Clone, Debug)]
pub struct Arrangement(Arc<RowSlab<i64>>);

impl Default for Arrangement {
    fn default() -> Self {
        Self::new(Vec::new(), 0)
    }
}

impl Arrangement {
    pub fn new(key: Vec<usize>, width: usize) -> Arrangement {
        Self(Arc::new(RowSlab::new(width, Some(key))))
    }
    pub fn clear(&mut self) {
        if let Some(own) = Arc::get_mut(&mut self.0) {
            own.clear();
        } else {
            self.0 = Arc::new(RowSlab::new(self.0.width, self.0.key.clone()));
        }
    }
    pub fn key_of(&self, r: &[Id]) -> Row {
        self.0
            .key
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|&c| r[c])
            .collect()
    }
    pub fn apply(&mut self, c: &[(Row, i64)]) {
        for (r, w) in c {
            self.add(r, *w);
        }
    }
    pub fn add(&mut self, r: &[Id], w: i64) {
        if w != 0 {
            let n = self.0.get(r).unwrap_or_default() + w;
            Arc::make_mut(&mut self.0).set(r, (n != 0).then_some(n));
        }
    }
    pub fn get(&self, k: &[Id]) -> impl Iterator<Item = (&[Id], i64)> + '_ {
        self.0.bucket(k)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&[Id], i64)> {
        self.0.iter()
    }
    const HEADER: u64 =
        (std::mem::size_of::<RowSlab<i64>>() + 2 * std::mem::size_of::<usize>()) as u64;
    pub fn bytes(&self) -> u64 {
        self.0.bytes()
            + Self::HEADER
            + self
                .0
                .key
                .as_ref()
                .map_or(0, |key| (key.capacity() * size_of::<usize>()) as u64)
    }
    fn detach_bytes(&mut self) -> u64 {
        // A weak reference in another build may upgrade during this pass.
        // Only a unique allocation is certain to stay private until add.
        if Arc::get_mut(&mut self.0).is_none() {
            self.bytes()
        } else {
            0
        }
    }

    pub fn growth(&mut self) -> u64 {
        self.detach_bytes() + self.0.growth()
    }

    /// Weight changes and removals can detach, but never insert a row.
    fn growth_for(&mut self, row: &[Id], weight: i64) -> u64 {
        if weight == 0 {
            return 0;
        }
        self.detach_bytes() + self.0.growth_for(row, true)
    }
    /// Include the independent annotation index even when a weight
    /// change does not grow the arranged rows.
    fn annotated_peak(
        &mut self,
        state: &AnnMap,
        row: &[Id],
        weight: i64,
        change: &prov::Ann,
    ) -> u64 {
        self.bytes()
            + self.growth_for(row, weight)
            + prov::map_bytes(state, row.len())
            + annotation_growth(state, row, change)
    }

    pub fn save(&self, w: &mut Writer) -> Result<()> {
        w.u64(self.0.len() as u64);
        for (r, n) in self.iter() {
            w.row(r)?;
            w.i64(n);
        }
        Ok(())
    }
    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        self.clear();
        let n = r.u64()?;
        let mut charged = 0;
        for _ in 0..n {
            let row = r.row()?;
            if row.len() != self.0.width {
                return Err(sparkles_core::error::Error::Corrupt(
                    "a view's state holds a row of another width".into(),
                ));
            }
            let w = r.i64()?;
            let next = self.bytes() + self.growth_for(&row, w);
            if next > charged {
                r.charge_state(next - charged)?;
                charged = next;
            }
            self.add(&row, w);
        }
        Ok(())
    }
}

/// A plan's text in one line, for describing conditions.
fn describe(n: &Node, vars: &[String]) -> String {
    let plan = n.plan(vars);
    fn line(p: &PlanNode) -> String {
        let mut s = p.operator.clone();
        if let Some(d) = &p.detail {
            s.push_str(&format!("({d})"));
        }
        if !p.children.is_empty() {
            let c: Vec<String> = p.children.iter().map(line).collect();
            s.push_str(&format!("[{}]", c.join(", ")));
        }
        s
    }
    line(&plan)
}

/// Visit matching rows of one join side without cloning arrangement buckets, keeping any
/// BGP probe's [`ScratchLease`](super::budget::ScratchLease) alive until the callback
/// finishes consuming the probe vector.
#[allow(clippy::too_many_arguments)]
pub(crate) fn for_each_side_match(
    p: &mut Pass,
    node: &Node,
    arr: Option<&Arrangement>,
    which: super::pass::Which,
    key: &[Id],
    seed: &[(usize, Id)],
    mut f: impl FnMut(&[Id], i64, &Pass) -> Result<()>,
) -> Result<()> {
    match arr {
        Some(a) => {
            for (r, w) in a.get(key) {
                p.tick()?;
                f(r, w, p)?;
            }
            Ok(())
        }
        None => match node.as_bgp() {
            Some(b) => {
                let (rows, lease) = b.probe_charged(p, which, seed)?;
                for (r, w) in &rows {
                    p.tick()?;
                    f(r, *w, p)?;
                }
                drop(rows);
                drop(lease);
                Ok(())
            }
            None => Err(sparkles_core::error::Error::Corrupt(
                "a join side without an arrangement is not a pattern".into(),
            )),
        },
    }
}

/// Annotated counterpart of [`for_each_side_match`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn for_each_side_match_a(
    p: &mut Pass,
    node: &Node,
    arr: Option<&Arrangement>,
    ann: Option<&AnnMap>,
    which: super::pass::Which,
    key: &[Id],
    seed: &[(usize, Id)],
    mut f: impl FnMut(&[Id], i64, &prov::Ann, &Pass) -> Result<()>,
) -> Result<()> {
    match (arr, ann) {
        (Some(a), Some(m)) => {
            for (r, w) in a.get(key) {
                p.tick()?;
                let ann = prov::get(m, r, p.prov);
                f(r, w, &ann, p)?;
            }
            Ok(())
        }
        _ => match node.as_bgp() {
            Some(b) => {
                let (rows, lease) = b.probe_a_charged(p, which, seed)?;
                for (r, w, ann) in &rows {
                    p.tick()?;
                    f(r, *w, ann, p)?;
                }
                drop(rows);
                drop(lease);
                Ok(())
            }
            None => Err(sparkles_core::error::Error::Corrupt(
                "a join side without annotated state is not a pattern".into(),
            )),
        },
    }
}

/// [`side_matches`] with annotations: an arrangement's rows carry the annotations of
/// `ann`, and a pattern's rows the quads they matched.
#[allow(clippy::too_many_arguments)]
pub fn side_matches_a(
    p: &mut Pass,
    node: &Node,
    arr: Option<&Arrangement>,
    ann: Option<&AnnMap>,
    which: super::pass::Which,
    key: &[Id],
    seed: &[(usize, Id)],
) -> Result<AChanges> {
    match (arr, ann) {
        (Some(a), Some(m)) => Ok(a
            .get(key)
            .map(|(r, w)| (r.into(), w, prov::get(m, r, p.prov)))
            .collect()),
        _ => match node.as_bgp() {
            Some(b) => b.probe_a(p, which, seed),
            None => Err(sparkles_core::error::Error::Corrupt(
                "a join side without annotated state is not a pattern".into(),
            )),
        },
    }
}

/// The rows of one side of a join that can match a row of the other side: from the
/// side's arrangement, or by probing the side's patterns at a snapshot.
pub fn side_matches(
    p: &mut Pass,
    node: &Node,
    arr: Option<&Arrangement>,
    which: super::pass::Which,
    key: &[Id],
    seed: &[(usize, Id)],
) -> Result<Changes> {
    match arr {
        Some(a) => Ok(a.get(key).map(|(r, w)| (r.into(), w)).collect()),
        None => match node.as_bgp() {
            Some(b) => b.probe(p, which, seed),
            None => Err(sparkles_core::error::Error::Corrupt(
                "a join side without an arrangement is not a pattern".into(),
            )),
        },
    }
}

#[test]
fn shared_arrangements_check_generation_and_detach_on_write_or_clear() {
    let mut pool = ArrangementPool::default();
    let make = || {
        let mut a = Arrangement::new(vec![0], 1);
        a.add(&[Id::from_i64(7).unwrap()], 3);
        a
    };
    let mut a = make();
    let mut b = make();
    let mut c = make();
    pool.intern(1, &mut a);
    pool.intern(1, &mut b);
    pool.intern(2, &mut c);
    assert!(Arc::ptr_eq(&a.0, &b.0));
    assert!(!Arc::ptr_eq(&a.0, &c.0));
    let before = a.bytes() + a.growth();
    a.add(&[Id::from_i64(9).unwrap()], 5);
    assert!(a.bytes() + b.bytes() <= before);
    assert_eq!(a.iter().count(), 2);
    assert_eq!(b.iter().count(), 1);
    let mut d = make();
    pool.intern(1, &mut d);
    assert!(Arc::ptr_eq(&b.0, &d.0));
    d.clear();
    assert_eq!(d.iter().count(), 0);
    a.clear();
    assert_eq!(b.iter().next().unwrap().1, 3);
    assert_eq!(a.iter().count(), 0);
}

#[test]
fn default_arrangement_has_an_empty_key() {
    let mut a = Arrangement::default();
    assert_eq!(a.get(&[]).count(), 0);
    a.add(&[], 2);
    assert_eq!(a.get(&[]).next(), Some((&[][..], 2)));
    a.add(&[], -2);
    assert_eq!(a.get(&[]).count(), 0);
}

#[test]
fn sharing_limit_includes_the_key() {
    let mut pool = ArrangementPool::default();
    let mut a = Arrangement::new(Vec::with_capacity(1024 * 1024 / size_of::<usize>()), 1);
    a.add(&[Id(1)], 1);
    assert!(a.bytes() > 1024 * 1024);
    pool.intern(1, &mut a);
    assert!(pool.entries.is_empty());
}

#[test]
fn full_arrangement_edits_only_require_detachment_when_shared() {
    let mut a = Arrangement::new(vec![0], 1);
    for i in 0..28 {
        a.add(&[Id(i)], 1);
    }
    let budget = crate::budget::ViewBudget::new(Some(a.bytes()), None);
    budget.try_set_state(a.bytes()).unwrap();
    let mut scratch = budget.scratch_lease();
    assert!(scratch.try_set(a.growth_for(&[Id(30)], 1)).is_err());
    for w in [1, -2] {
        scratch.try_set(a.growth_for(&[Id(1)], w)).unwrap();
        a.add(&[Id(1)], w);
    }
    assert_eq!(a.get(&[Id(1)]).count(), 0);
    let reader = a.clone();
    assert_eq!(a.growth_for(&[Id(2)], -1), a.bytes());
    a.add(&[Id(2)], -1);
    assert_eq!(reader.get(&[Id(2)]).count(), 1);
}

#[test]
fn annotated_rehash_includes_the_retired_table() {
    let mut state = AnnMap::default();
    let change = prov::Ann::Count(1);
    for i in 0..3 {
        state.insert(Box::new([Id(i)]), change.clone());
    }
    assert_eq!(state.len(), state.capacity());
    let retired = state.allocation_size() as u64;
    let before = prov::map_bytes(&state, 1);
    assert_eq!(annotation_growth(&state, &[Id(1)], &change), change.bytes());
    let peak = before + annotation_growth(&state, &[Id(4)], &change);
    state.insert(Box::new([Id(4)]), change);
    assert_eq!(peak, prov::map_bytes(&state, 1) + retired);
}
