//! Horn bounds for an ontology whose run of Tier D fell back and left axioms out.
//!
//! Let `O` be the ontology and `D` its axioms that are not Horn. The module builds two
//! kinds of Horn ontologies from `O` by rewriting the axioms of `D` and leaving every
//! other axiom as it is, and lets the Horn rules classify each of them in full.
//!
//! *The lower bound.* Every axiom of `L` is entailed by `O`: a disjunction in a positive
//! position is replaced by `owl:Thing` or by named classes that an earlier lower bound
//! proved above each of its disjuncts, and a construct that is not Horn in a negative
//! position is replaced by `owl:Nothing`. So every subsumption, type and inconsistency
//! of `L` holds in `O`.
//!
//! *An upper bound.* Every axiom of `O` is entailed by `U`: a disjunction in a positive
//! position is replaced by one of its disjuncts, an at-most restriction of two or more by
//! an at-most restriction of one, and a construct that is not Horn in a negative position
//! by `owl:Thing`. A model of `U` is a model of `O`, so a consistent `U` proves `O`
//! consistent, and every subsumption and type of `O` holds in `U`. Each upper bound picks
//! its disjuncts by a different rule.
//!
//! *The sandwich.* For a class `C` that some consistent upper bound leaves satisfiable,
//! `L(C) ⊆ O(C) ⊆ U(C)` for every such bound, so `C` has its exact row in `L` when the
//! intersection of those rows adds no class to `L(C)`. The same holds for the named
//! types of an individual. A class that is unsatisfiable in `L` is unsatisfiable in `O`.
//! This is the scheme of the lower and upper bounds of PAGOdA (Zhou, Cuenca Grau, Nenov,
//! Kaminski and Horrocks, JAIR 2015), with the Horn rules in place of a Datalog engine.
//!
//! *The classes left.* Let `G` be the classes whose rows the bounds leave apart, `A` the
//! assertions and keys of `O`, and `M` the bottom module of `G` in `O \ A`. When some
//! upper bound proved `O` consistent, no axiom of `O` holds a top or bottom object
//! property and `M` holds no individual, the argument of layer 3 of
//! [`crate::transform`]'s coverage gives `O(C) = M(C)` for every `C` of `G`. Take a
//! model `K` of `O` and a model `I` of `M` with an element of `C` outside `D`, and extend
//! `I` to a model `J` of the axioms of `O \ A` by making every name outside the module's
//! signature empty. In the disjoint union of `K` and `J`, with the individuals where `K`
//! has them, an expression has on `K`'s part the extension it has in `K`, and on `J`'s
//! part the extension it has in `J` with every nominal empty. The axioms of `M` hold no
//! nominal, and an axiom outside `M` is bottom-local, which no rule of locality bases on
//! a nominal being inhabited, so both parts satisfy `O \ A`, and `K` satisfies `A`. A
//! complete run of Tier D on `M`, which holds no assertion, then gives `G` its rows.
//!
//! *The answer.* The Horn rules classify the last lower bound again with the named
//! hierarchy of `M` beside it. Every row and type they derive holds in `O`, the classes
//! and individuals outside `G` already had their exact rows, and each class of `G` gets
//! the row of `M`. Any run that leaves an axiom out withdraws the certificate, and the
//! caller keeps the answer of the fallback.
use super::certified::{Rows, Session, admit, sort};
use super::*;
use crate::transform::{Meter, Stopped, bottom_module_refs};
use AxiomKind as K;
use ClassExpression as C;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeSet;

pub(super) fn enabled(limits: &Limits) -> bool {
    limits.bounds
}

/// The most upper bounds, each with its own pick of disjuncts.
const UPPERS: usize = 4;
/// The most lower bounds refined by the common superclasses of an earlier one.
const ROUNDS: usize = 4;
/// The most nodes of one axiom's expressions that a rewrite visits.
const EXPR_NODES: usize = 4096;
/// The most entries of the rows that the closures and comparisons of one call read.
const ROW_WORK: usize = 1 << 26;

fn thing() -> C {
    C::Class(Class::thing())
}

fn nothing() -> C {
    C::Class(Class::nothing())
}

fn is(c: &C, iri: &str) -> bool {
    matches!(c, C::Class(k) if k.as_str() == iri)
}

/// The rows of every satisfiable node of a taxonomy: the nodes above it, sorted.
struct Closure {
    above: Vec<Box<[u32]>>,
    top: u32,
    bottom: u32,
}

impl Closure {
    fn has(&self, node: u32, other: u32) -> bool {
        node == other
            || other == self.top
            || self.above[node as usize].binary_search(&other).is_ok()
    }
}

struct Scratch<'a> {
    meter: &'a Meter<'a>,
    limits: &'a Limits,
    work: Cell<usize>,
}

impl Scratch<'_> {
    /// Charges entries read, polls, and says whether the call is still within its bound.
    fn spend(&self, n: usize) -> Result<bool, Error> {
        let before = self.work.get();
        let now = before.saturating_add(n);
        self.work.set(now);
        if before / RANGE_POLL_STEP != now / RANGE_POLL_STEP {
            poll(self.limits)?;
        }
        Ok(now <= ROW_WORK)
    }

    fn grow(&self, bytes: usize) -> Result<(), Error> {
        admit(self.meter.grow(bytes), self.limits)
    }

    fn push<T>(&self, v: &mut Vec<T>, x: T) -> Result<(), Error> {
        admit(self.meter.push(v, x), self.limits)
    }

    fn reserve<T>(&self, v: &mut Vec<T>, additional: usize) -> Result<(), Error> {
        admit(self.meter.reserve(v, additional), self.limits)
    }
}

fn closure(tax: &Taxonomy, s: &Scratch<'_>) -> Result<Option<Closure>, Error> {
    let nodes = tax.nodes();
    let n = nodes.len();
    if n >= u32::MAX as usize {
        return Ok(None);
    }
    let (Some(top), Some(bottom)) = (
        tax.node_of_iri(crate::vocab::OWL_THING),
        tax.node_of_iri(crate::vocab::OWL_NOTHING),
    ) else {
        return Ok(None);
    };
    // the state of each node and a stack no deeper than the nodes, freed with the row
    // in hand when the rows are done
    let scratch = n.saturating_mul(1 + size_of::<(u32, u32)>());
    s.grow(
        n.saturating_mul(size_of::<Box<[u32]>>())
            .saturating_add(scratch),
    )?;
    let mut above: Vec<Box<[u32]>> = vec![Box::default(); n];
    // 0 not met, 1 on the stack, 2 done
    let mut state = vec![0u8; n];
    state[bottom] = 2;
    let mut stack: Vec<(u32, u32)> = Vec::new();
    let mut row: Vec<u32> = Vec::new();
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        state[start] = 1;
        stack.push((start as u32, 0));
        while let Some(frame) = stack.last_mut() {
            if !s.spend(1)? {
                return Ok(None);
            }
            let x = frame.0;
            let parents = &nodes[x as usize].parents;
            if let Some(&p) = parents.get(frame.1 as usize) {
                frame.1 += 1;
                match state[p] {
                    0 => {
                        state[p] = 1;
                        stack.push((p as u32, 0));
                    }
                    // a taxonomy has no cycle, and a row over one would not end
                    1 => return Ok(None),
                    _ => {}
                }
                continue;
            }
            row.clear();
            for &p in parents {
                if p == bottom {
                    return Ok(None);
                }
                if !s.spend(1 + above[p].len())? {
                    return Ok(None);
                }
                s.reserve(&mut row, 1 + above[p].len())?;
                row.push(p as u32);
                row.extend_from_slice(&above[p]);
            }
            sort(&mut row, s.limits)?;
            row.dedup();
            s.grow(row.len() * size_of::<u32>())?;
            above[x as usize] = row.as_slice().into();
            state[x as usize] = 2;
            stack.pop();
        }
    }
    s.meter.free(scratch.saturating_add(vec_bytes(&row)));
    Ok(Some(Closure {
        above,
        top: top as u32,
        bottom: bottom as u32,
    }))
}

/// The named classes that a lower bound proved above every disjunct of a union.
struct Common<'t> {
    tax: &'t Taxonomy,
    rows: &'t Closure,
    s: &'t Scratch<'t>,
    /// what stopped the read of a union, a cancellation, a deadline or a refusal of
    /// memory, for the rewrite's caller to return
    stopped: RefCell<Option<Error>>,
}

impl Common<'_> {
    /// The classes above every disjunct of `cs`, or `None` for a union that has none
    /// below `owl:Thing`, that a disjunct of another form keeps open or whose rows pass
    /// the call's bound. A stop is kept in [`Common::stopped`].
    fn of(&self, cs: &BTreeSet<C>) -> Option<C> {
        let mut held = 0;
        let found = self.least(cs, &mut held);
        self.s.meter.free(held);
        found.unwrap_or_else(|e| {
            self.stopped.borrow_mut().get_or_insert(e);
            None
        })
    }

    /// `held` takes the bytes of the row in hand, which the caller frees.
    fn least(&self, cs: &BTreeSet<C>, held: &mut usize) -> Result<Option<C>, Error> {
        let mut common: Option<Vec<u32>> = None;
        for c in cs {
            let C::Class(k) = c else { return Ok(None) };
            let Some(n) = self.tax.node_of(k) else {
                return Ok(None);
            };
            let n = n as u32;
            // a disjunct that the lower bound proved empty adds nothing to the union
            if n == self.rows.bottom {
                continue;
            }
            let above = &self.rows.above[n as usize];
            if !self.s.spend(above.len() + 1)? {
                return Ok(None);
            }
            common = Some(match common {
                None => {
                    let bytes = (above.len() + 1) * size_of::<u32>();
                    self.s.grow(bytes)?;
                    *held = bytes;
                    let mut v = Vec::with_capacity(above.len() + 1);
                    v.extend_from_slice(above);
                    if let Err(at) = v.binary_search(&n) {
                        v.insert(at, n);
                    }
                    v
                }
                Some(mut v) => {
                    v.retain(|&m| m == n || above.binary_search(&m).is_ok());
                    v
                }
            });
        }
        let Some(common) = common else {
            return Ok(Some(nothing()));
        };
        let mut least = Vec::new();
        for &m in &common {
            if m == self.rows.top {
                continue;
            }
            if !self.s.spend(common.len())? {
                return Ok(None);
            }
            // a common class with another common class below it adds nothing
            let covered = common
                .iter()
                .any(|&o| o != m && self.rows.above[o as usize].binary_search(&m).is_ok());
            if !covered {
                let Some(class) = self.tax.node(m as usize).classes.first() else {
                    return Ok(None);
                };
                least.push(C::Class(class.clone()));
            }
        }
        Ok(match least.len() {
            0 => None,
            1 => least.pop(),
            _ => Some(C::ObjectIntersectionOf(least.into_iter().collect())),
        })
    }
}

/// One rewrite of an axiom that is not Horn: `up` makes the axiom stronger and else
/// weaker, and `pos` is the polarity of the expression in hand, positive on the right of
/// an inclusion.
struct Rewrite<'t> {
    up: bool,
    pick: usize,
    common: Option<&'t Common<'t>>,
    left: usize,
    /// the most disjuncts of a union that a pick chose from
    width: usize,
}

impl Rewrite<'_> {
    /// An expression below `e` when the rewrite wants a smaller one in this position,
    /// which is a positive position of an upper bound or a negative one of a lower
    /// bound, and else an expression above `e`.
    fn expr(&mut self, e: &C, pos: bool) -> Option<C> {
        self.left = self.left.checked_sub(1)?;
        let small = self.up == pos;
        let edge = || if small { nothing() } else { thing() };
        Some(match e {
            C::ObjectIntersectionOf(cs) => C::ObjectIntersectionOf(
                cs.iter()
                    .map(|c| self.expr(c, pos))
                    .collect::<Option<_>>()?,
            ),
            C::ObjectUnionOf(cs) if pos && cs.len() >= 2 => {
                if small {
                    self.width = self.width.max(cs.len());
                    self.expr(cs.iter().nth(self.pick % cs.len())?, pos)?
                } else {
                    self.common.and_then(|c| c.of(cs)).unwrap_or_else(thing)
                }
            }
            C::ObjectUnionOf(cs) => C::ObjectUnionOf(
                cs.iter()
                    .map(|c| self.expr(c, pos))
                    .collect::<Option<_>>()?,
            ),
            C::ObjectOneOf(ns) if pos && ns.len() >= 2 => {
                if small {
                    self.width = self.width.max(ns.len());
                    C::ObjectOneOf(
                        ns.iter()
                            .nth(self.pick % ns.len())
                            .cloned()
                            .into_iter()
                            .collect(),
                    )
                } else {
                    thing()
                }
            }
            C::ObjectComplementOf(c) if pos => {
                C::ObjectComplementOf(Box::new(self.expr(c, false)?))
            }
            C::ObjectComplementOf(_) => edge(),
            C::ObjectSomeValuesFrom(p, c) => {
                C::ObjectSomeValuesFrom(p.clone(), Box::new(self.expr(c, pos)?))
            }
            C::ObjectAllValuesFrom(p, c) if pos => {
                C::ObjectAllValuesFrom(p.clone(), Box::new(self.expr(c, pos)?))
            }
            C::ObjectAllValuesFrom(..) => edge(),
            C::ObjectMinCardinality(n, p, f) if pos || *n <= 1 => {
                C::ObjectMinCardinality(*n, p.clone(), self.filler(f, pos)?)
            }
            C::ObjectMinCardinality(_, p, f) => {
                if small {
                    nothing()
                } else {
                    let f = self.filler(f, pos)?.map_or_else(thing, |b| *b);
                    C::ObjectSomeValuesFrom(p.clone(), Box::new(f))
                }
            }
            C::ObjectMaxCardinality(n, p, f) if pos && *n <= 1 => {
                C::ObjectMaxCardinality(*n, p.clone(), self.filler(f, false)?)
            }
            C::ObjectMaxCardinality(_, p, f) if pos => {
                if small {
                    C::ObjectMaxCardinality(1, p.clone(), self.filler(f, false)?)
                } else {
                    thing()
                }
            }
            C::ObjectMaxCardinality(..) => edge(),
            C::ObjectExactCardinality(n, p, f) => {
                let least = self.expr(&C::ObjectMinCardinality(*n, p.clone(), f.clone()), pos)?;
                let most = self.expr(&C::ObjectMaxCardinality(*n, p.clone(), f.clone()), pos)?;
                C::ObjectIntersectionOf([least, most].into_iter().collect())
            }
            other => other.clone(),
        })
    }

    fn filler(&mut self, f: &Option<Box<C>>, pos: bool) -> Option<Option<Box<C>>> {
        match f {
            None => Some(None),
            Some(c) => Some(Some(Box::new(self.expr(c, pos)?))),
        }
    }

    fn sub(&mut self, l: &C, r: &C, out: &mut Vec<K>) -> Option<()> {
        let l = self.expr(l, false)?;
        let r = self.expr(r, true)?;
        if !is(&l, crate::vocab::OWL_NOTHING) && !is(&r, crate::vocab::OWL_THING) {
            out.push(K::SubClassOf(l, r));
        }
        Some(())
    }

    /// The axioms that stand for `ax` in the bound, or `None` for an axiom the rewrite
    /// does not cover or whose expressions pass its bound.
    fn axiom(&mut self, ax: &K, out: &mut Vec<K>) -> Option<()> {
        match ax {
            K::SubClassOf(l, r) => self.sub(l, r, out)?,
            K::EquivalentClasses(cs) => {
                let mut prev = cs.iter().next_back()?;
                for c in cs {
                    self.sub(prev, c, out)?;
                    if cs.len() == 2 {
                        self.sub(c, prev, out)?;
                        break;
                    }
                    prev = c;
                }
            }
            K::DisjointClasses(cs) => {
                let mut kept = Vec::new();
                for c in cs.iter() {
                    let c = self.expr(c, false)?;
                    if !is(&c, crate::vocab::OWL_NOTHING) {
                        kept.push(c);
                    }
                }
                if kept.len() >= 2 {
                    out.push(K::DisjointClasses(kept.into_iter().collect()));
                }
            }
            K::DisjointUnion(a, cs) => {
                let a = C::Class(a.clone());
                let union = C::ObjectUnionOf(cs.iter().cloned().collect());
                self.sub(&a, &union, out)?;
                for c in cs.iter() {
                    self.sub(c, &a, out)?;
                }
                self.axiom(&K::DisjointClasses(cs.clone()), out)?;
            }
            K::ObjectPropertyDomain(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ObjectPropertyDomain(p.clone(), c));
                }
            }
            K::ObjectPropertyRange(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ObjectPropertyRange(p.clone(), c));
                }
            }
            K::DataPropertyDomain(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::DataPropertyDomain(p.clone(), c));
                }
            }
            K::ClassAssertion(c, i) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ClassAssertion(c, i.clone()));
                }
            }
            _ => return None,
        }
        Some(())
    }
}

/// The Horn axioms that stand for `triggers` in one bound, and the most disjuncts a pick
/// chose from. `None` when an upper bound cannot cover an axiom. A lower bound leaves
/// such an axiom out, which only makes it weaker.
fn variant(
    triggers: &[&K],
    up: bool,
    pick: usize,
    common: Option<&Common<'_>>,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    let mut owned = Vec::new();
    let mut made = Vec::new();
    let mut width = 0;
    for &ax in triggers {
        if !s.spend(1)? {
            return Ok(None);
        }
        let mut rw = Rewrite {
            up,
            pick,
            common,
            left: EXPR_NODES,
            width: 0,
        };
        made.clear();
        let covered = rw.axiom(ax, &mut made).is_some();
        width = width.max(rw.width);
        if let Some(e) = common.and_then(|c| c.stopped.borrow_mut().take()) {
            return Err(e);
        }
        if !s.spend(EXPR_NODES - rw.left)? {
            return Ok(None);
        }
        if !covered {
            if up {
                return Ok(None);
            }
            continue;
        }
        for k in made.drain(..) {
            let horn = dl::is_horn_polled(&k, &mut || poll(s.limits))?;
            if !horn {
                if up {
                    return Ok(None);
                }
                continue;
            }
            s.grow(dl_reduce::axiom_retained_heap_bytes(&k))?;
            s.push(&mut owned, k)?;
        }
    }
    Ok(Some((owned, width)))
}

fn heap(owned: &[K]) -> usize {
    owned
        .iter()
        .map(dl_reduce::axiom_retained_heap_bytes)
        .sum::<usize>()
}

/// Bytes that the meter holds for a saturation, given back when the saturation drops.
struct Held<'m> {
    meter: &'m Meter<'m>,
    bytes: usize,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.meter.free(self.bytes);
    }
}

/// The saturation of a bound's complete run. The run admitted its state against the
/// memory limit, and the meter holds that state for as long as the saturation lives, so
/// that what the call reads and builds beside it is admitted beside it.
struct Live<'m> {
    sat: Saturation,
    held: Held<'m>,
}

/// A complete run of a bound: its saturation, whether it is consistent, its taxonomy and
/// statistics, and the bytes that were live beside it. The meter does not hold the
/// taxonomy, which the caller admits when it keeps it.
type Ran<'m> = (Live<'m>, bool, Taxonomy, Stats, usize);

/// One complete run of a component in a saturation of its own. A run that leaves an
/// axiom out, passes a bound or is refused memory gives no answer.
fn component(
    session: &Session<'_>,
    rows: &[&K],
    beside: usize,
    horn: bool,
    runs: &mut usize,
) -> Result<Option<(Saturation, bool, Taxonomy, Stats)>, Error> {
    *runs += 1;
    let mut sat = Saturation::new();
    // the run of Tier D on a module is the certificate's last step, with no fallback
    sat.settling = !horn;
    match session.exact(&mut sat, rows, None, beside, horn) {
        Ok(Some((ok, tax, stats))) => Ok(Some((sat, ok, tax, stats))),
        Ok(None) | Err(Error::Memory { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The named types of a run as pairs of an individual and a node of `tax`, sorted.
/// `None` for a run that names an individual or a class the call does not hold, and past
/// the work bound.
fn types(
    sat: &Saturation,
    tax: &Taxonomy,
    names: &[&NamedIndividual],
    s: &Scratch<'_>,
) -> Result<Option<Vec<u64>>, Error> {
    let mut pairs = Vec::new();
    let mut failed: Option<Error> = None;
    // a name that the bound's taxonomy or the call does not hold, or the call's work bound
    let mut declined = false;
    let visited = sat.visit_realization(&mut |ind, classes| {
        let Ok(i) = names.binary_search_by(|n| n.as_str().cmp(ind)) else {
            declined = true;
            return false;
        };
        for c in classes {
            let Some(n) = tax.node_of_iri(c) else {
                declined = true;
                return false;
            };
            match s.spend(1) {
                Ok(true) => {}
                Ok(false) => {
                    declined = true;
                    return false;
                }
                Err(e) => {
                    failed = Some(e);
                    return false;
                }
            }
            if let Err(e) = s.push(&mut pairs, (i as u64) << 32 | n as u64) {
                failed = Some(e);
                return false;
            }
        }
        true
    });
    if let Some(e) = failed {
        return Err(e);
    }
    if declined || visited != Some(Some(true)) {
        return Ok(None);
    }
    sort(&mut pairs, s.limits)?;
    pairs.dedup();
    Ok(Some(pairs))
}

struct Upper {
    tax: Taxonomy,
    rows: Closure,
    /// pairs of an individual and a node of this bound's taxonomy
    types: Vec<u64>,
}

/// An upper bound read against one lower bound.
struct Against {
    /// this bound's node of each node of the lower bound
    node_of: Vec<u32>,
    /// the lower bound's nodes of the classes of each of this bound's nodes
    lower_of: Vec<Box<[u32]>>,
}

fn against(up: &Upper, low: &Taxonomy, s: &Scratch<'_>) -> Result<Option<Against>, Error> {
    let n = low.nodes().len();
    s.grow(n * size_of::<u32>() + up.tax.nodes().len() * size_of::<Box<[u32]>>())?;
    let mut node_of = vec![u32::MAX; n];
    for (i, node) in low.nodes().iter().enumerate() {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let Some(c) = node.classes.first() {
            let Some(m) = up.tax.node_of(c) else {
                return Ok(None);
            };
            node_of[i] = m as u32;
        }
    }
    let mut lower_of: Vec<Box<[u32]>> = vec![Box::default(); up.tax.nodes().len()];
    let mut row = Vec::new();
    for (m, node) in up.tax.nodes().iter().enumerate() {
        row.clear();
        for c in &node.classes {
            if !s.spend(1)? {
                return Ok(None);
            }
            let Some(l) = low.node_of(c) else {
                return Ok(None);
            };
            row.push(l as u32);
        }
        row.sort_unstable();
        row.dedup();
        s.grow(row.len() * size_of::<u32>())?;
        lower_of[m] = row.as_slice().into();
    }
    Ok(Some(Against { node_of, lower_of }))
}

/// The nodes of the lower bound whose rows the upper bounds do not close, and whether
/// the bounds leave the types of some individual apart. `None` past the work bound.
fn gaps(
    low: &Taxonomy,
    rows: &Closure,
    low_types: &[u64],
    uppers: &[Upper],
    s: &Scratch<'_>,
) -> Result<Option<(Vec<u32>, bool)>, Error> {
    let mut read = Vec::new();
    for up in uppers {
        let Some(a) = against(up, low, s)? else {
            return Ok(None);
        };
        s.push(&mut read, a)?;
    }
    let mut open = Vec::new();
    let mut usable: Vec<(usize, u32)> = Vec::new();
    for (x, node) in low.nodes().iter().enumerate() {
        let x = x as u32;
        if x == rows.bottom || node.classes.is_empty() {
            continue;
        }
        usable.clear();
        for (k, up) in uppers.iter().enumerate() {
            let m = read[k].node_of[x as usize];
            if m != up.rows.bottom {
                usable.push((k, m));
            }
        }
        let Some(&(first, at)) = usable.first() else {
            s.push(&mut open, x)?;
            continue;
        };
        let above = &uppers[first].rows.above[at as usize];
        let mut apart = false;
        'row: for &m in std::iter::once(&at).chain(above.iter()) {
            for &l in read[first].lower_of[m as usize].iter() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if rows.has(x, l) {
                    continue;
                }
                // every other bound that leaves the class satisfiable must agree
                let all = usable[1..].iter().all(|&(k, mine)| {
                    let theirs = read[k].node_of[l as usize];
                    theirs != u32::MAX && uppers[k].rows.has(mine, theirs)
                });
                if all {
                    apart = true;
                    break 'row;
                }
            }
        }
        if apart {
            s.push(&mut open, x)?;
        }
    }
    // the types that every upper bound gives an individual, as nodes of the lower bound
    let mut shared: Option<Vec<u64>> = None;
    for (k, up) in uppers.iter().enumerate() {
        let mut mine = Vec::new();
        for &pair in &up.types {
            for &l in read[k].lower_of[(pair & u32::MAX as u64) as usize].iter() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                s.push(&mut mine, pair & !(u32::MAX as u64) | l as u64)?;
            }
        }
        sort(&mut mine, s.limits)?;
        mine.dedup();
        // a lower bound's type that an upper bound lacks breaks the order of the bounds
        if !s.spend(low_types.len())? {
            return Ok(None);
        }
        if low_types.iter().any(|p| mine.binary_search(p).is_err()) {
            return Ok(None);
        }
        shared = Some(match shared {
            None => mine,
            Some(mut v) => {
                v.retain(|p| mine.binary_search(p).is_ok());
                v
            }
        });
    }
    let apart = shared.is_none_or(|v| v.iter().any(|p| low_types.binary_search(p).is_err()));
    Ok(Some((open, apart)))
}

fn mentions_individual(ax: &K) -> bool {
    visit_axiom_entities(ax, &mut |e| match e {
        EntityRef::NamedIndividual(_) | EntityRef::AnonymousIndividual => Err(()),
        _ => Ok(()),
    })
    .is_err()
}

fn assertion(ax: &K) -> bool {
    matches!(
        ax,
        K::ClassAssertion(..)
            | K::ObjectPropertyAssertion(..)
            | K::NegativeObjectPropertyAssertion(..)
            | K::DataPropertyAssertion(..)
            | K::NegativeDataPropertyAssertion(..)
            | K::SameIndividual(_)
            | K::DifferentIndividuals(_)
            | K::HasKey(..)
            | K::Declaration(Entity::NamedIndividual(_))
    )
}

/// What a call spent, for the statistics of the run that keeps or drops its answer.
#[derive(Default)]
pub(super) struct Effort {
    /// the complete runs of components that the call started
    pub(super) runs: usize,
    /// the classes whose rows the module's run of Tier D settled
    pub(super) settled: usize,
}

/// Classifies `rows` in full from Horn bounds, or declines. `held` is the answer of the
/// fallback, which stays live beside the call, and `fallback_consistent` is its verdict.
/// On an answer the saturation holds the state of the last lower bound's run, as it
/// would after a run on those axioms.
///
/// A fallback that found its axioms inconsistent already has the ontology's verdict, and
/// no upper bound of an inconsistent ontology has a model. The call then makes the first
/// lower bound's run only. An inconsistent run of that bound leaves no axiom out and is
/// the answer, and the call declines when the run is consistent.
pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    held: usize,
    fallback_consistent: bool,
    effort: &mut Effort,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    let start = Instant::now();
    let retained = sat.pre_plan_live_bytes_poll(session.held.saturating_add(held), limits)?;
    let accept = |n| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits,
        work: Cell::new(0),
    };
    let beside = |meter: &Meter<'_>| {
        retained
            .saturating_sub(session.held)
            .saturating_add(meter.mark())
    };

    // the axioms that every bound keeps, those it rewrites, and the names of the latter
    let mut base: Vec<&K> = Vec::new();
    let mut triggers: Vec<&K> = Vec::new();
    let mut classes: Vec<&Class> = Vec::new();
    let mut individuals: Vec<&NamedIndividual> = Vec::new();
    let mut mentioned: Vec<&NamedIndividual> = Vec::new();
    let mut plain_roles = true;
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        if !logical(ax) {
            continue;
        }
        let horn = matches!(ax, K::Declaration(_)) || dl::is_horn_polled(ax, &mut || poll(limits))?;
        let mut ours = true;
        visit_axiom_entities(ax, &mut |e| {
            match e {
                EntityRef::Class(c) => {
                    if c.as_str().starts_with(dl_reduce::PREFIX) {
                        ours = false;
                    }
                    if !horn {
                        s.push(&mut classes, c)?;
                    }
                }
                EntityRef::NamedIndividual(n) => {
                    if n.as_str().starts_with(dl_reduce::PREFIX) {
                        ours = false;
                    }
                    s.push(&mut individuals, n)?;
                    if !horn {
                        s.push(&mut mentioned, n)?;
                    }
                }
                EntityRef::ObjectProperty(p)
                    if matches!(
                        p.as_str(),
                        crate::vocab::OWL_TOP_OBJECT_PROPERTY
                            | crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY
                    ) =>
                {
                    plain_roles = false
                }
                _ => {}
            }
            Ok::<(), Error>(())
        })?;
        if !ours {
            return Ok(None);
        }
        if horn {
            s.push(&mut base, ax)?;
        } else {
            s.push(&mut triggers, ax)?;
        }
    }
    if triggers.is_empty() {
        return Ok(None);
    }
    for v in [&mut individuals, &mut mentioned] {
        sort(v, limits)?;
        v.dedup();
    }
    sort(&mut classes, limits)?;
    classes.dedup();
    // every bound keeps the names of the axioms it rewrites, so that the taxonomies and
    // the realizations of the bounds range over the same classes and individuals
    let mut names: Vec<K> = Vec::new();
    for &c in &classes {
        s.grow(c.as_str().len())?;
        s.push(&mut names, K::Declaration(Entity::Class(c.clone())))?;
    }
    for &n in &mentioned {
        s.grow(n.as_str().len())?;
        s.push(
            &mut names,
            K::ClassAssertion(thing(), Individual::Named(n.clone())),
        )?;
    }
    drop((classes, mentioned));
    for k in &names {
        s.push(&mut base, k)?;
    }

    let run = |owned: &[K],
               extra: &[K],
               horn: bool,
               runs: &mut usize|
     -> Result<Option<Ran<'_>>, Error> {
        let len = base.len() + owned.len() + extra.len();
        let bytes = len * size_of::<&K>();
        s.grow(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
        let mut refs: Vec<&K> = Vec::with_capacity(len);
        refs.extend(base.iter().copied());
        refs.extend(owned.iter());
        refs.extend(extra.iter());
        let with = beside(&meter);
        let answer = component(session, &refs, with, horn, runs);
        drop(refs);
        meter.free(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>());
        let Some((sat, ok, tax, stats)) = answer? else {
            return Ok(None);
        };
        // The run counts what it keeps above the bytes it was given, the session's and
        // `with`, and its taxonomy within that. The rest is the saturation's state.
        debug_assert!(stats.memory >= session.held.saturating_add(with));
        let state = stats
            .memory
            .saturating_sub(session.held.saturating_add(with))
            .saturating_sub(stats.taxonomy_memory)
            .saturating_add(size_of::<Saturation>());
        s.grow(state)?;
        let held = Held {
            meter: s.meter,
            bytes: state,
        };
        Ok(Some((Live { sat, held }, ok, tax, stats, with)))
    };

    // the first lower bound
    let Some((mut lower, _)) = variant(&triggers, false, 0, None, &s)? else {
        return Ok(None);
    };
    let Some((low, consistent, mut low_tax, low_stats, low_with)) =
        run(&lower, &[], true, &mut effort.runs)?
    else {
        return Ok(None);
    };
    let finish = |sat: &mut Saturation,
                  live: Live<'_>,
                  consistent: bool,
                  tax: Taxonomy,
                  mut stats: Stats,
                  with: usize|
     -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
        // the meter holds the answer's saturation, and its taxonomy is live beside it
        let live_bytes = beside(&meter).saturating_add(tax.estimated_bytes());
        let mut outside = session.outside(rows, live_bytes)?;
        outside.taken = outside.horn + outside.disjunctive;
        stats.outside_el = outside;
        stats.tier = outside.tier();
        stats.memory = stats.memory.saturating_sub(with);
        stats.peak_memory = session.peak.get();
        stats.added = rows.len();
        stats.removed = 0;
        stats.index += start
            .elapsed()
            .saturating_sub(stats.index + stats.saturation + stats.marking + stats.taxonomy);
        let Live {
            sat: mut answer,
            held,
        } = live;
        answer.query_cache_parent = sat.query_cache_parent.clone();
        answer.distinct_axioms = sat.distinct_axioms;
        answer.incremental_intent = sat.incremental_intent;
        answer.projected = true;
        *sat = answer;
        drop(held);
        Ok(Some((consistent, tax, stats)))
    };
    if !consistent {
        // the lower bound has no model, so the ontology has none
        return finish(sat, low, false, low_tax, low_stats, low_with);
    }
    if !fallback_consistent {
        // the ontology has no model, so no upper bound has one, and this lower bound
        // does not show it
        return Ok(None);
    }
    // The types are read while the saturation lives, and the rows are closed after it
    // drops, so that the two are not held at once.
    s.grow(low_tax.estimated_bytes())?;
    let Some(mut low_types) = types(&low.sat, &low_tax, &individuals, &s)? else {
        return Ok(None);
    };
    drop((low, low_stats));
    let Some(mut low_rows) = closure(&low_tax, &s)? else {
        return Ok(None);
    };

    // the upper bounds, one for each pick until the picks repeat
    let mut uppers: Vec<Upper> = Vec::new();
    let mut picks = 1;
    let mut pick = 0;
    while pick < picks {
        let Some((owned, width)) = variant(&triggers, true, pick, None, &s)? else {
            break;
        };
        picks = width.clamp(1, UPPERS);
        pick += 1;
        let answer = run(&owned, &[], true, &mut effort.runs)?;
        meter.free(heap(&owned) + vec_bytes(&owned));
        drop(owned);
        let Some((up, true, tax, _, _)) = answer else {
            continue;
        };
        s.grow(tax.estimated_bytes())?;
        let Some(types) = types(&up.sat, &tax, &individuals, &s)? else {
            return Ok(None);
        };
        drop(up);
        let Some(rows) = closure(&tax, &s)? else {
            return Ok(None);
        };
        s.push(&mut uppers, Upper { tax, rows, types })?;
    }

    // refine the lower bound by the classes it proved above every disjunct of a union.
    // Without an upper bound nothing proves the ontology consistent, and the refined
    // lower bounds can still prove that it is not.
    let (mut open, mut apart) = if uppers.is_empty() {
        (Vec::new(), true)
    } else {
        let Some(found) = gaps(&low_tax, &low_rows, &low_types, &uppers, &s)? else {
            return Ok(None);
        };
        found
    };
    for _ in 0..ROUNDS {
        if open.is_empty() && !apart {
            break;
        }
        let common = Common {
            tax: &low_tax,
            rows: &low_rows,
            s: &s,
            stopped: RefCell::new(None),
        };
        let Some((refined, _)) = variant(&triggers, false, 0, Some(&common), &s)? else {
            return Ok(None);
        };
        // a lower bound keeps what the earlier ones held, so that the bounds only grow
        let refined_bytes = heap(&refined) + vec_bytes(&refined);
        s.grow(lower.len() * size_of::<&K>())?;
        let mut have: Vec<&K> = lower.iter().collect();
        sort(&mut have, limits)?;
        let mut more: Vec<K> = Vec::new();
        for k in refined {
            if !s.spend(1)? {
                return Ok(None);
            }
            if have.binary_search(&&k).is_err() {
                s.grow(dl_reduce::axiom_retained_heap_bytes(&k))?;
                s.push(&mut more, k)?;
            }
        }
        drop(have);
        sort(&mut more, limits)?;
        more.dedup();
        meter.free(refined_bytes + lower.len() * size_of::<&K>());
        if more.is_empty() {
            break;
        }
        let Some((next, consistent, tax, stats, with)) =
            run(&lower, &more, true, &mut effort.runs)?
        else {
            return Ok(None);
        };
        if !consistent {
            // a model of the ontology would be a model of this bound, so no upper bound
            // can have had one, and the call declines if one claims to
            debug_assert!(
                uppers.is_empty(),
                "a refined lower bound is inconsistent beside a consistent upper bound"
            );
            if !uppers.is_empty() {
                return Ok(None);
            }
            return finish(sat, next, false, tax, stats, with);
        }
        s.grow(tax.estimated_bytes())?;
        let Some(next_types) = types(&next.sat, &tax, &individuals, &s)? else {
            return Ok(None);
        };
        drop(next);
        let Some(rows) = closure(&tax, &s)? else {
            return Ok(None);
        };
        meter.free(low_tax.estimated_bytes());
        for k in more {
            s.push(&mut lower, k)?;
        }
        low_tax = tax;
        low_rows = rows;
        low_types = next_types;
        if uppers.is_empty() {
            continue;
        }
        let Some((now_open, now_apart)) = gaps(&low_tax, &low_rows, &low_types, &uppers, &s)?
        else {
            return Ok(None);
        };
        let progress = now_open.len() < open.len() || (apart && !now_apart);
        open = now_open;
        apart = now_apart;
        if !progress {
            break;
        }
    }
    // the bounds decide no type of an individual that they leave apart
    if apart {
        return Ok(None);
    }
    drop((uppers, low_types));

    // the classes left take their rows from a run of Tier D on their module
    let mut generators = Rows::default();
    if !open.is_empty() {
        if !plain_roles {
            return Ok(None);
        }
        let mut seed: Vec<&Class> = Vec::new();
        for &x in &open {
            for c in &low_tax.node(x as usize).classes {
                if !matches!(
                    c.as_str(),
                    crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                ) {
                    s.push(&mut seed, c)?;
                }
            }
        }
        let mut terminology: Vec<&K> = Vec::new();
        for (i, &ax) in rows.iter().enumerate() {
            if i.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            if logical(ax) && !assertion(ax) {
                s.push(&mut terminology, ax)?;
            }
        }
        let stopped = OnceCell::new();
        let stop = || record_stop(limits, &stopped);
        let module = match bottom_module_refs(&terminology, &seed, &stop, &meter) {
            Ok(Some(m)) => m,
            Ok(None) | Err(Stopped::Memory) => return Ok(None),
            Err(Stopped::Caller) => return Err(stopped.into_inner().unwrap_or(Error::Cancelled)),
        };
        for (i, &ax) in module.iter().enumerate() {
            if i.is_multiple_of(128) {
                poll(limits)?;
            }
            if mentions_individual(ax) {
                return Ok(None);
            }
        }
        effort.settled = seed.len();
        drop((seed, terminology));
        s.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
        let Some((_, true, hierarchy, _)) =
            component(session, &module, beside(&meter), false, &mut effort.runs)?
        else {
            return Ok(None);
        };
        drop(module);
        s.grow(hierarchy.estimated_bytes())?;
        generators = Rows::from_taxonomy(&hierarchy, &meter, limits)?;
    }
    drop((low_rows, open));

    let Some((answer, true, tax, stats, with)) =
        run(&lower, &generators.axioms, true, &mut effort.runs)?
    else {
        return Ok(None);
    };
    finish(sat, answer, true, tax, stats, with)
}

#[cfg(test)]
mod tests;
