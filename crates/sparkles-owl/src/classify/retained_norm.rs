//! The normalized axioms that a kept OWL 2 EL run holds between runs, so that an edit
//! normalizes only the axioms it adds and removes (roadmap item 1254).
//!
//! A run that keeps its EL contexts would otherwise normalize every axiom again after
//! each edit. [`RetainedNorm`] holds what the last normalization gave as counted
//! multisets, together with how many held axioms name each class, which is what makes
//! a class part of the run's signature. An edit normalizes its added and removed
//! axioms, patches the counts, and gives back the [`Axioms`] that a normalization of
//! every axiom would give, up to the order of the inclusions. The state is built by a
//! kept run that came with an edit and normalized every axiom, or optionally during the
//! initial cold run of an incremental-intent [`super::Classifier`] when it fits the
//! memory budget, and it is checked once against that run's own signature before it is
//! kept.

use super::dl_clause::{hash_table_bytes, next_vec_cap};
use super::index::{Axioms, Ex, Interner, MAX_DEPTH};
use super::{Error, Limits, PhysHashMap, poll};
use crate::model::AxiomKind;
use crate::vocab;
use rustc_hash::{FxHashMap, FxHashSet};

#[cfg(test)]
thread_local! {
    /// The kept runs on this thread that patched the retained state.
    pub(super) static PATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The kept runs on this thread that left out the profile check of every axiom
    /// (roadmap item 1365).
    pub(super) static PROFILE_SCANS_SKIPPED: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The kept runs on this thread that left out the datatype checker's check of every
    /// axiom (roadmap item 1365).
    pub(super) static DT_SCANS_SKIPPED: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The builds on this thread that ran the datatype checker's check of every axiom.
    pub(super) static DT_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Bytes that tests add to the retention estimate, so that a budget refuses it.
    pub(super) static EXTRA_ESTIMATE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Set by tests whose memory calibration does not take the kept state into account,
    /// so that their runs keep none.
    pub(super) static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The chunks of the last parallel normalization on this thread.
    pub(super) static CHUNKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The bound that the last patch admitted for what it allocates, and how much the
    /// kept state grew.
    pub(super) static GROWTH: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
    /// The kept runs on this thread that read the changed expressions from their index
    /// patch in place of a comparison of two indexes (roadmap item 1365).
    pub(super) static PATCHED_INVALIDATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The builds on this thread that handed the last index back untouched to a run
    /// that reads the changes from the patch, and the runs that took what their build
    /// left, after it ended or stopped (roadmap item 1365).
    pub(super) static HANDBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The polls of the tracked OWL 2 EL invalidation on this thread (roadmap item 1365).
    pub(super) static EL_INVALIDATE_POLLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    pub(super) static HANDBACKS_TAKEN: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The kept runs on this thread that patched their index in place (roadmap item 1365).
    pub(super) static INDEX_PATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The memory stops of patched runs that went back to the fresh retry instead of a
    /// partial answer.
    pub(super) static PARTIAL_RETRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The peak of the last assembly of tracked EL dependencies without the kept
    /// normalized axioms, and their bytes, which the assembly counts beside it.
    pub(super) static ASSEMBLY: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
    /// The class and individual occurrences that [`each_entity`] has visited on this thread, counted
    /// before it polls, so that a test sees where the walk stopped.
    pub(super) static VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The largest bound that the normalization of an edit admitted for one axiom.
    pub(super) static DELTA_BOUND: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Set by a test to make the next first attempt at a taxonomy refuse as over the
    /// memory budget, so that the run sheds its optional state and tries again.
    pub(super) static TAXONOMY_HALT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The polls of the copies of disjointness sets, counted before each poll.
    pub(super) static COPY_POLLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The first normalization of an edit's premises on this thread, once a test arms
    /// it with `Some(Premise::default())`.
    pub(super) static PREMISE: std::cell::Cell<Option<Premise>> =
        const { std::cell::Cell::new(None) };
    /// Set by a test to make the states that runs keep on this thread take their
    /// individual counts as out of step with the held axioms, as a base whose met
    /// individuals differ from those its axioms name does.
    pub(super) static INEXACT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Set by a test to make runs on this thread read every axiom, as a run whose scan
    /// for interchangeable class assertions the budget refuses does.
    pub(super) static NO_INTERCHANGE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// The kept runs on this thread that patched their retained taxonomy incrementally.
    pub(super) static TAXONOMY_PATCHES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The kept runs on this thread that reused the cached immutable `Taxonomy` in O(1)
    /// on the zero-change incremental path without rematerializing nodes.
    pub(super) static TAXONOMY_ZERO_CHANGE_REUSES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The entries that runs on this thread read to collect the cleared classes for a
    /// taxonomy patch.
    pub(super) static TAX_DIRTY_WORK: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// Set by a test to make taxonomy patches on this thread count every cleared class as
    /// changed, so that a patch without changes reaches its recomputation.
    pub(super) static TAXONOMY_ALL_CHANGED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// The cleared classes that taxonomy patches on this thread left out of their affected
    /// set, since they derived the superclasses that the taxonomy gave them.
    pub(super) static TAXONOMY_ROWS_KEPT: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The kept runs on this thread that patched their retained coverage incrementally.
    pub(super) static COVERAGE_PATCHES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The runs on this thread that built a fresh retained coverage cache.
    pub(super) static COVERAGE_BUILDS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The kept runs on this thread that executed differential additive EL+ saturation
    /// without clearing existing contexts.
    pub(super) static DIFF_ADDITIVE_RUNS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// The kept runs on this thread that entered differential additive EL+ saturation,
    /// counted before its first poll, so that a test sees which path a stopped run took.
    pub(super) static DIFF_ADDITIVE_ENTERED: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// What [`PREMISE`] records of a normalization of premises.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Premise {
    /// it started, and so passed the build's baseline
    pub ran: bool,
    /// it ended
    pub done: bool,
    /// the bytes the build's budget held when it started
    pub entry: usize,
    /// the most bytes it allocated beyond what was live when it started, when a test
    /// measures the allocations
    pub peak: usize,
    /// it stopped with an error
    pub refused: bool,
}

/// Records the first normalization of premises in [`PREMISE`] once a test arms it.
#[cfg(test)]
pub(super) struct PremiseProbe {
    live: Option<usize>,
}

#[cfg(test)]
impl PremiseProbe {
    pub(super) fn enter(it: &Interner) -> Self {
        if !PREMISE.with(|c| c.get()).is_some_and(|p| !p.ran) {
            return PremiseProbe { live: None };
        }
        let entry = it.ranges.budget.as_ref().map_or(0, |b| b.peak());
        let live = super::numeric::tests::restart_peak();
        PREMISE.with(|c| {
            c.set(Some(Premise {
                ran: true,
                entry,
                ..Premise::default()
            }))
        });
        PremiseProbe { live: Some(live) }
    }

    pub(super) fn exit(self, refused: bool) {
        let Some(live) = self.live else {
            return;
        };
        let peak = super::numeric::tests::sample().peak.saturating_sub(live);
        PREMISE.with(|c| {
            c.set(c.get().map(|p| Premise {
                done: true,
                peak,
                refused,
                ..p
            }))
        });
    }
}

/// Sets one of the test flags above for the life of the guard and gives back the value
/// it had when the guard drops, also when a test panics, so that later tests on the
/// same thread see the default.
#[cfg(test)]
pub(super) struct Scoped<T: Copy + 'static> {
    key: &'static std::thread::LocalKey<std::cell::Cell<T>>,
    was: T,
}

#[cfg(test)]
impl<T: Copy + 'static> Scoped<T> {
    pub(super) fn set(key: &'static std::thread::LocalKey<std::cell::Cell<T>>, v: T) -> Self {
        let was = key.with(|c| c.replace(v));
        Scoped { key, was }
    }
}

#[cfg(test)]
impl<T: Copy + 'static> Drop for Scoped<T> {
    fn drop(&mut self) {
        let was = self.was;
        self.key.with(|c| c.set(was));
    }
}

/// The number of entries between polls in the loops over every retained entry.
pub(super) const POLL_STEP: usize = 4096;

/// Counts the `n` entries that a loop is about to copy in one step into `work`, the
/// entries since its last poll, and polls first when they reach [`POLL_STEP`], so that
/// a loop over wide sets polls by the entries it copies and not only by the sets. The
/// answer is the new count, which is `n` after a poll, since those entries are copied
/// after it.
fn poll_by(work: usize, n: usize, limits: &Limits) -> Result<usize, Error> {
    let n = n.max(1);
    let work = work.saturating_add(n);
    if work >= POLL_STEP {
        #[cfg(test)]
        COPY_POLLS.with(|c| c.set(c.get() + 1));
        poll(limits)?;
        return Ok(n);
    }
    Ok(work)
}

/// A copy of the disjointness set `d`, with the capacity of its length as `d.clone()`
/// gives it, made [`POLL_STEP`] classes at a time with a [`poll_by`] before each step,
/// so that one wide set does not copy past a deadline or a cancellation. `work` counts
/// the classes since the last poll.
fn copy_set(d: &[Ex], work: &mut usize, limits: &Limits) -> Result<Vec<Ex>, Error> {
    if d.is_empty() {
        *work = poll_by(*work, 0, limits)?;
        return Ok(Vec::new());
    }
    let mut v = Vec::with_capacity(d.len());
    for part in d.chunks(POLL_STEP) {
        *work = poll_by(*work, part.len(), limits)?;
        v.extend_from_slice(part);
    }
    Ok(v)
}

/// The bytes of one entry of the table of inclusions.
const SUB_ENTRY: usize = std::mem::size_of::<((Ex, Ex), u32)>();

pub(super) struct RetainedNorm {
    /// how many held axioms gave each inclusion
    subs: PhysHashMap<(Ex, Ex), u32>,
    /// the sum of the counts in `subs`, the inclusions a flattening gives
    sub_count: usize,
    /// the disjointness sets in the order the runs gave them, once for each axiom
    disjoint: Vec<Vec<Ex>>,
    /// the classes of the sets in `disjoint`, each a copy without spare capacity
    disjoint_elems: usize,
    /// the classes of declarations, once for each declaration
    declared: Vec<Ex>,
    /// what no class axiom changes: the role, data, key and individual parts, as the
    /// normalization of every axiom gave them
    rest: Axioms,
    /// the bytes of `rest`, which no edit changes
    rest_bytes: usize,
    /// for each class id, how many held axioms name the class in their signature
    mentions: Vec<u32>,
    /// for each individual id, how often the held axioms, including declarations, name
    /// the named individual, which makes the normalization meet it, and for an anonymous
    /// individual, which no edit that patches names, 1 when the normalization met it
    /// (roadmap item 1365)
    individuals: Vec<u32>,
    /// whether those counts follow the held axioms, which a run whose normalization met
    /// other individuals than its axioms' signatures name does not have, and then
    /// `individuals` holds the met flags and an edit that names an individual
    /// normalizes every axiom
    individuals_exact: bool,
    /// whether the run that kept the state read a list without the class assertions
    /// that another one stands for (roadmap item 1281), which a patch over the list
    /// of a later run needs to match, since an edit that patches names no anonymous
    /// individual and so leaves the same assertions out (roadmap item 1365)
    pub(super) filtered: bool,
}

/// Whether the normalized delta holds only what a class axiom or an assertion about
/// named individuals gives: inclusions, disjointness sets, declared classes and the
/// individuals of assertions (roadmap item 1365).
pub(super) fn class_only(ax: &Axioms) -> bool {
    ax.role_subs.is_empty()
        && ax.chains.is_empty()
        && ax.reflexive.is_empty()
        && ax.ranges.is_empty()
        && ax.data_ranges.is_empty()
        && ax.functional.is_empty()
        && ax.dt_ranges.is_empty()
        && ax.dt_disjoint.is_empty()
        && ax.keys.is_empty()
        && ax.horn.is_none()
        && ax.dl.is_none()
}

/// Whether the normalized additive delta holds only EL+ constructs supported by
/// differential additive saturation (class axioms, named-individual assertions, object
/// role inclusions/chains/reflexivity/ranges, and object-only `HasKey` axioms).
pub(super) fn additive_el_only(ax: &Axioms) -> bool {
    ax.data_ranges.is_empty()
        && ax.functional.is_empty()
        && ax.dt_ranges.is_empty()
        && ax.dt_disjoint.is_empty()
        && ax.keys.iter().all(|k| k.data.is_empty())
        && ax.horn.is_none()
        && ax.dl.is_none()
}

/// [`each_entity`] without individuals, which tests of the walk call.
#[cfg(test)]
pub(super) fn each_class(
    k: &AxiomKind,
    it: &Interner,
    limits: &Limits,
    f: &mut impl FnMut(u32),
) -> Result<bool, Error> {
    each_entity(k, it, limits, f, None)
}

/// Calls `f` with the class id of each class that the signature of `k` names, once for
/// each occurrence, without the top and bottom classes, which the interner never marks
/// as met, and `ind`, when given, with the individual id of each named individual that
/// the signature names, once for each occurrence, through the interner's canonical map
/// as its normalization reads it, including in declarations (roadmap item 1365).
/// The walk returns `Ok(false)` when the interner lacks a name. It allocates nothing,
/// polls every [`POLL_STEP`] occurrences and stops at a failed poll or a missing name,
/// so that a wide axiom does not run past a deadline or a cancellation.
pub(super) fn each_entity(
    k: &AxiomKind,
    it: &Interner,
    limits: &Limits,
    f: &mut impl FnMut(u32),
    mut ind: Option<&mut dyn FnMut(u32)>,
) -> Result<bool, Error> {
    enum Stop {
        Missing,
        Halt(Error),
    }
    // the occurrences visited, shared by the walks of classes and individuals
    let seen = std::cell::Cell::new(0usize);
    let tick = || {
        #[cfg(test)]
        VISITS.with(|v| v.set(v.get() + 1));
        seen.set(seen.get() + 1);
        if seen.get().is_multiple_of(POLL_STEP) {
            poll(limits).map_err(Stop::Halt)?;
        }
        Ok(())
    };
    let walk = crate::model::Signature::try_visit_classes_and_individuals(
        k,
        &mut |c| {
            tick()?;
            match c.as_str() {
                vocab::OWL_THING | vocab::OWL_NOTHING => Ok(()),
                _ => match it.classes.get(c) {
                    Some(id) => {
                        f(id);
                        Ok(())
                    }
                    None => Err(Stop::Missing),
                },
            }
        },
        &mut |n| {
            let Some(g) = ind.as_mut() else {
                return Ok(());
            };
            tick()?;
            let n = it.canon.as_ref().and_then(|m| m.get(n)).unwrap_or(n);
            match it.individuals.get(n) {
                Some(id) => {
                    g(id);
                    Ok(())
                }
                None => Err(Stop::Missing),
            }
        },
    );
    match walk {
        Ok(()) => Ok(true),
        Err(Stop::Missing) => Ok(false),
        Err(Stop::Halt(e)) => Err(e),
    }
}

/// The bytes that growing a vector of `len` entries of `size` bytes with capacity `cap`
/// by `add` entries in one reservation allocates, at most: the new buffer, which the old
/// one overlaps until it is copied, at the larger of the need and the next capacity of
/// the vector's growth, which starts from its minimum non-zero capacity.
pub(super) fn vec_growth(len: usize, cap: usize, add: usize, size: usize) -> usize {
    let need = len.saturating_add(add);
    if need <= cap {
        0
    } else {
        need.max(next_vec_cap(cap, size).unwrap_or(usize::MAX))
            .saturating_mul(size)
    }
}

/// The most bytes that a vector of `len` entries of `size` bytes with capacity `cap`
/// allocates while `add` entries are pushed one at a time: the last buffer of its growth
/// and the one before it, which overlap while the entries move.
pub(super) fn push_peak(len: usize, cap: usize, add: usize, size: usize) -> usize {
    let need = len.saturating_add(add);
    if need <= cap {
        return 0;
    }
    let (mut prev, mut c) = (cap, cap);
    while c < need {
        prev = c;
        match next_vec_cap(c, size) {
            Some(n) => c = n,
            None => return usize::MAX,
        }
    }
    c.saturating_add(prev).saturating_mul(size)
}

/// The walk of one axiom's class expressions by [`normalize_bound`].
#[derive(Default)]
struct Shape {
    /// the expressions walked, for the polls
    nodes: usize,
    /// whether the normalization may fail and intern the axiom's signature: an
    /// expression nested past the depth limit or one that
    /// [`index::class_expression`](super::index::class_expression) refuses
    fails: bool,
}

impl Shape {
    /// The most bytes of operand vectors that the normalization of `c` at `depth` holds
    /// at once. An intersection collects its operands into a vector while it normalizes
    /// them one after another, so it holds its own vector, at the capacity that its
    /// growth reaches and with the buffer before it, beside the largest of its operands'.
    /// The depth follows `class_expression`, which refuses an expression deeper than
    /// [`MAX_DEPTH`] and does not descend into it.
    fn ce(
        &mut self,
        c: &crate::model::ClassExpression,
        depth: usize,
        limits: &Limits,
    ) -> Result<usize, Error> {
        use crate::model::ClassExpression as C;
        use crate::model::ObjectPropertyExpression as P;
        self.nodes += 1;
        if self.nodes.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if depth > MAX_DEPTH {
            self.fails = true;
            return Ok(0);
        }
        match c {
            C::Class(_) => Ok(0),
            C::ObjectIntersectionOf(cs) => self.list(cs.iter(), depth + 1, limits),
            C::ObjectSomeValuesFrom(p, f) => {
                self.fails |= matches!(p, P::InverseOf(_));
                self.ce(f, depth + 1, limits)
            }
            C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => {
                self.fails |= matches!(p, P::InverseOf(_));
                Ok(0)
            }
            C::ObjectOneOf(is) => {
                self.fails |= is.len() != 1;
                Ok(0)
            }
            // what the patch never meets, which the normalization refuses or reads
            // with data ranges that may refuse it
            _ => {
                self.fails = true;
                Ok(0)
            }
        }
    }

    /// [`Shape::ce`] for a list of expressions at `depth`, which the normalization
    /// collects into one vector.
    fn list<'a>(
        &mut self,
        cs: impl ExactSizeIterator<Item = &'a crate::model::ClassExpression>,
        depth: usize,
        limits: &Limits,
    ) -> Result<usize, Error> {
        let own = push_peak(0, 0, cs.len(), std::mem::size_of::<Ex>());
        let mut child = 0usize;
        for c in cs {
            child = child.max(self.ce(c, depth, limits)?);
        }
        Ok(own.saturating_add(child))
    }
}

/// An upper bound of the bytes that [`index::intern_signature`](super::index::intern_signature)
/// allocates for `k`: the vector of borrowed classes, which the call compacts in place as
/// it fills and which grows no further than one entry for each time the axiom names a
/// class. The bound charges that many entries, although a repeated class takes one
/// (roadmap item 1365). The walk polls every [`POLL_STEP`] classes and allocates nothing.
fn signature_bound(k: &AxiomKind, limits: &Limits) -> Result<usize, Error> {
    let mut classes = 0usize;
    crate::model::Signature::try_visit_classes_and_individuals(
        k,
        &mut |_| {
            classes += 1;
            if classes.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            Ok::<(), Error>(())
        },
        &mut |_| Ok(()),
    )?;
    Ok(push_peak(
        0,
        0,
        classes,
        std::mem::size_of::<&crate::model::Class>(),
    ))
}

/// An upper bound of the bytes that the normalization of `k` allocates beside the
/// interner, when it adds to `out`. The normalization collects the operands of each list
/// of the axiom's class expressions into a vector, and normalizes the members of a list
/// one after another, so the operand vectors live at once are those along one path into
/// the expressions, which [`Shape`] bounds. The lists of `out` grow by what the axiom's
/// kind adds: a `SubClassOf` and a domain one inclusion, an equivalence of n expressions
/// at most n inclusions, a disjointness at most n - 1 inclusions and one set, which is the
/// top-level operand vector moved into `out`, and a declaration one class. An axiom whose
/// normalization may fail, by an expression nested past the depth limit or one the
/// classifier refuses, then interns its signature, whose vector of borrowed classes the
/// bound adds ([`signature_bound`]). An axiom of another kind may add an entry to every list of
/// `out` for each name it mentions and two more, with two vectors of that many entries
/// and its signature beside them. The interner's growth for new names and expressions is
/// left out. The walk polls every [`POLL_STEP`] expressions and allocates nothing. The
/// caller admits the bound before it normalizes `k` (roadmap item 1254).
pub(super) fn normalize_bound(
    k: &AxiomKind,
    out: &Axioms,
    limits: &Limits,
) -> Result<usize, Error> {
    use crate::model::ObjectPropertyExpression as P;
    use AxiomKind as K;
    let mut s = Shape::default();
    // the scratch of the class expressions, the inclusions, sets and classes the axiom
    // adds to `out`, or `None` for an axiom of another kind
    let class_kind = match k {
        K::Declaration(_) => Some((0, 0, 0, 1)),
        K::SubClassOf(a, b) => {
            let a = s.ce(a, 0, limits)?;
            let b = s.ce(b, 0, limits)?;
            Some((a.max(b), 1, 0, 0))
        }
        K::EquivalentClasses(cs) => Some((s.list(cs.iter(), 0, limits)?, cs.len(), 0, 0)),
        K::DisjointClasses(cs) => Some((
            s.list(cs.iter(), 0, limits)?,
            cs.len().saturating_sub(1),
            1,
            0,
        )),
        K::ObjectPropertyDomain(p, c) => {
            s.fails |= matches!(p, P::InverseOf(_));
            Some((s.ce(c, 0, limits)?, 1, 0, 0))
        }
        _ => None,
    };
    let (scratch, lists) = match class_kind {
        Some((scratch, subs, sets, classes)) => {
            let lists = push_peak(out.subs.len(), out.subs.capacity(), subs, 8)
                .saturating_add(push_peak(
                    out.disjoint.len(),
                    out.disjoint.capacity(),
                    sets,
                    24,
                ))
                .saturating_add(push_peak(
                    out.classes.len(),
                    out.classes.capacity(),
                    classes,
                    4,
                ));
            (scratch, lists)
        }
        None => {
            s.fails = true;
            let mut n = 0usize;
            crate::model::visit_axiom_entities(k, &mut |_| {
                n += 1;
                if n.is_multiple_of(POLL_STEP) {
                    poll(limits)?;
                }
                Ok::<(), Error>(())
            })?;
            // the class expressions of the kinds that normalize one
            let ce = match k {
                K::ObjectPropertyRange(_, c)
                | K::ClassAssertion(c, _)
                | K::DataPropertyDomain(_, c)
                | K::HasKey(c, _, _) => s.ce(c, 0, limits)?,
                _ => 0,
            };
            let scratch = push_peak(0, 0, n, std::mem::size_of::<Ex>())
                .saturating_mul(2)
                .saturating_add(ce);
            let add = n.saturating_add(2);
            let grow = |len: usize, cap: usize, size: usize| push_peak(len, cap, add, size);
            let lists = [
                grow(out.subs.len(), out.subs.capacity(), 8),
                grow(out.disjoint.len(), out.disjoint.capacity(), 24),
                grow(out.classes.len(), out.classes.capacity(), 4),
                grow(out.role_subs.len(), out.role_subs.capacity(), 8),
                grow(
                    out.chains.len(),
                    out.chains.capacity(),
                    std::mem::size_of::<(Vec<super::index::Role>, super::index::Role)>(),
                ),
                grow(out.reflexive.len(), out.reflexive.capacity(), 4),
                grow(out.ranges.len(), out.ranges.capacity(), 8),
                grow(out.data_ranges.len(), out.data_ranges.capacity(), 8),
                grow(out.functional.len(), out.functional.capacity(), 4),
                grow(out.dt_ranges.len(), out.dt_ranges.capacity(), 8),
                grow(out.dt_disjoint.len(), out.dt_disjoint.capacity(), 8),
                grow(out.keys.len(), out.keys.capacity(), 72),
                grow(out.individuals.len(), out.individuals.capacity(), 4),
            ]
            .into_iter()
            .fold(0, usize::saturating_add);
            (scratch, lists)
        }
    };
    let signature = if s.fails {
        signature_bound(k, limits)?
    } else {
        0
    };
    // and the first leaf of the map of axioms used in part, with room to spare
    Ok(lists
        .saturating_add(scratch)
        .saturating_add(signature)
        .saturating_add(PARTIAL_ENTRY))
}

/// The bytes that recording one axiom used in part can allocate: a leaf of the map that
/// holds them, which is about 280 bytes.
const PARTIAL_ENTRY: usize = 512;

/// The scratch of [`remove_last`] for `n` entries of type `T`: the table of wanted
/// entries, which overlaps its last rehash, and the positions.
fn remove_scratch<T>(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    hash_table_bytes(n, std::mem::size_of::<(&T, u32)>())
        .saturating_mul(2)
        .saturating_add(n.saturating_mul(std::mem::size_of::<usize>()))
}

/// Removes from `v` the last occurrence of each entry of `gone`, counting repeats, in one
/// pass from the end that keeps the order of the rest, and moves only the entries after
/// the first one it removes. `false` when `v` lacks one.
pub(super) fn remove_last<T: Eq + std::hash::Hash>(
    v: &mut Vec<T>,
    gone: &[T],
    limits: &Limits,
) -> Result<bool, Error> {
    if gone.is_empty() {
        return Ok(true);
    }
    let mut want: FxHashMap<&T, u32> = FxHashMap::default();
    for (i, g) in gone.iter().enumerate() {
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        *want.entry(g).or_insert(0) += 1;
    }
    let mut left = gone.len();
    // positions to remove, found from the end and so in descending order
    let mut at = Vec::with_capacity(gone.len());
    for (i, e) in v.iter().enumerate().rev() {
        if left == 0 {
            break;
        }
        if i.is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if let Some(c) = want.get_mut(e)
            && *c > 0
        {
            *c -= 1;
            left -= 1;
            at.push(i);
        }
    }
    drop(want);
    if left > 0 {
        return Ok(false);
    }
    // the entries before the first removed one stay where they are
    let first = *at.last().expect("an entry to remove");
    let mut write = first;
    for read in first..v.len() {
        if (read - first).is_multiple_of(POLL_STEP) {
            poll(limits)?;
        }
        if at.last() == Some(&read) {
            at.pop();
            continue;
        }
        v.swap(write, read);
        write += 1;
    }
    v.truncate(write);
    Ok(true)
}

impl RetainedNorm {
    /// An upper estimate of the most bytes [`RetainedNorm::retain`] holds at once for
    /// the state and its scratch, from the normalized axioms `ax`, the run's
    /// disjointness sets, the number of the run's axioms that the check for repeats
    /// reads, 0 when it does not run, and the interner's classes and individuals, whose
    /// counts take 4 bytes each (roadmap item 1365). The
    /// table of seen axioms and the per-class stamps are freed before the table of
    /// inclusions and the copies are made, so only the larger of the two phases counts
    /// beside the class and individual counts.
    pub fn retain_estimate(
        ax: &Axioms,
        disjoint: &[Vec<Ex>],
        axioms: usize,
        classes: usize,
        individuals: usize,
    ) -> usize {
        let seen = if axioms == 0 {
            0
        } else {
            hash_table_bytes(axioms, std::mem::size_of::<usize>())
        };
        let stamps = classes.saturating_mul(4);
        let subs = hash_table_bytes(ax.subs.len(), SUB_ENTRY);
        let rest = ax
            .bytes()
            .saturating_sub(ax.subs.capacity().saturating_mul(8))
            .saturating_sub(ax.classes.capacity().saturating_mul(4));
        let copies = rest
            .saturating_add(disjoint.len().saturating_mul(24))
            .saturating_add(
                disjoint
                    .iter()
                    .map(|d| d.len().saturating_mul(4))
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(ax.classes.len().saturating_mul(4));
        classes
            .saturating_mul(4)
            .saturating_add(individuals.saturating_mul(4))
            .saturating_add(seen.saturating_add(stamps).max(subs.saturating_add(copies)))
            .saturating_add(256)
    }

    /// The state of a run that normalized every axiom of `axioms` into `ax` and the
    /// disjointness sets `disjoint`, which the run moved out of `ax`, and whose first
    /// `declared` classes are those of its declarations. `None` when the run cannot be kept
    /// this way: an axiom is held twice, which the counts would take for two axioms
    /// while an edit removes it once, or a held axiom's signature does not give the
    /// classes that the normalization met. `repeats` asks for the check for an axiom
    /// held twice, which a caller whose axioms are distinct skips.
    pub fn retain(
        ax: &Axioms,
        declared: usize,
        disjoint: &[Vec<Ex>],
        axioms: &[&AxiomKind],
        repeats: bool,
        it: &Interner,
        limits: &Limits,
    ) -> Result<Option<RetainedNorm>, Error> {
        poll(limits)?;
        let mut seen: FxHashSet<&AxiomKind> = if repeats {
            FxHashSet::with_capacity_and_hasher(axioms.len(), Default::default())
        } else {
            FxHashSet::default()
        };
        let classes = it.classes.len();
        let mut mentions = vec![0u32; classes];
        // the ordinal of the last logical axiom that named each class, so that an axiom
        // counts a class once however often it names it
        let mut stamps = vec![0u32; classes];
        let mut ordinal = 0u32;
        // how often the held axioms name each individual, and whether every count fits
        let mut individuals = vec![0u32; it.individuals.len()];
        let mut exact = true;
        for (i, &k) in axioms.iter().enumerate() {
            if i > 0 && i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if !super::logical(k) {
                continue;
            }
            if repeats && !seen.insert(k) {
                return Ok(None);
            }
            let Some(next) = ordinal.checked_add(1) else {
                return Ok(None);
            };
            ordinal = next;
            let named = each_entity(
                k,
                it,
                limits,
                &mut |id| {
                    let id = id as usize;
                    if stamps[id] != ordinal {
                        stamps[id] = ordinal;
                        mentions[id] += 1;
                    }
                },
                Some(&mut |id| match individuals.get_mut(id as usize) {
                    Some(c) => match c.checked_add(1) {
                        Some(n) => *c = n,
                        None => exact = false,
                    },
                    None => exact = false,
                }),
            )?;
            if !named {
                return Ok(None);
            }
        }
        drop(seen);
        drop(stamps);
        // the named individuals the counts name are those the normalization met, or the
        // state keeps the met flags and refuses edits that name an individual; an
        // anonymous individual, which the walk does not name, keeps its flag
        for (id, c) in individuals.iter_mut().enumerate() {
            if id > 0 && id.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            let met = it.met_individuals.get(id).copied().unwrap_or(false);
            if super::index::is_anonymous(&it.individuals[id]) {
                *c = u32::from(met);
            } else if met != (*c > 0) {
                exact = false;
            }
        }
        #[cfg(test)]
        if INEXACT.with(|c| c.get()) {
            exact = false;
        }
        if !exact {
            for (id, c) in individuals.iter_mut().enumerate() {
                if id > 0 && id.is_multiple_of(POLL_STEP) {
                    poll(limits)?;
                }
                *c = u32::from(it.met_individuals.get(id).copied().unwrap_or(false));
            }
        }
        // the classes the counts name are exactly those the normalization met
        let n = it.met.len().max(mentions.len());
        for id in 0..n {
            if id > 0 && id.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            let met = it.met.get(id).copied().unwrap_or(false);
            if met != (mentions.get(id).copied().unwrap_or(0) > 0) {
                return Ok(None);
            }
        }
        let mut subs: PhysHashMap<(Ex, Ex), u32> = PhysHashMap::default();
        if subs.try_reserve(ax.subs.len()).is_err() {
            return Err(Error::Memory {
                limit: limits.max_memory.unwrap_or(usize::MAX),
                used: usize::MAX,
            });
        }
        for (i, &pair) in ax.subs.iter().enumerate() {
            if i > 0 && i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            match subs.get_mut(&pair) {
                Some(c) => *c += 1,
                None => {
                    subs.insert(pair, 1);
                }
            }
        }
        let mut copied = Vec::with_capacity(disjoint.len());
        let mut disjoint_elems = 0usize;
        let mut work = 0usize;
        for d in disjoint {
            disjoint_elems += d.len();
            copied.push(copy_set(d, &mut work, limits)?);
        }
        if !disjoint.is_empty() {
            poll(limits)?;
        }
        let rest = Axioms {
            role_subs: ax.role_subs.clone(),
            chains: ax.chains.clone(),
            reflexive: ax.reflexive.clone(),
            ranges: ax.ranges.clone(),
            data_ranges: ax.data_ranges.clone(),
            functional: ax.functional.clone(),
            dt_ranges: ax.dt_ranges.clone(),
            dt_disjoint: ax.dt_disjoint.clone(),
            keys: ax.keys.clone(),
            individuals: ax.individuals.clone(),
            ..Axioms::default()
        };
        let rest_bytes = rest.bytes();
        if rest_bytes > 0 {
            poll(limits)?;
        }
        Ok(Some(RetainedNorm {
            subs,
            sub_count: ax.subs.len(),
            disjoint: copied,
            disjoint_elems,
            declared: ax.classes[..declared].to_vec(),
            rest,
            rest_bytes,
            mentions,
            individuals,
            individuals_exact: exact,
            filtered: false,
        }))
    }

    /// An upper bound of the bytes that [`RetainedNorm::apply`] allocates for the edit
    /// whose removed axioms normalize to `gone` and whose added axioms normalize to `new`,
    /// over an interner with `classes` classes and `individuals` individuals: the growth
    /// of the table of inclusions, of the lists of disjointness sets, declared classes,
    /// individuals of assertions, mention counts and individual counts, the copied sets,
    /// and the scratch of the removal and of the stamps that count the classes of the
    /// edit's axioms. The caller admits it before the patch allocates.
    pub fn apply_bound(
        &self,
        gone: &Axioms,
        new: &Axioms,
        classes: usize,
        individuals: usize,
    ) -> usize {
        let subs = self.subs.grow_bound(new.subs.len()).unwrap_or(usize::MAX);
        let disjoint = vec_growth(
            self.disjoint.len(),
            self.disjoint.capacity(),
            new.disjoint.len(),
            24,
        )
        .saturating_add(
            new.disjoint
                .iter()
                .map(|d| d.len().saturating_mul(4))
                .fold(0usize, usize::saturating_add),
        );
        let declared = vec_growth(
            self.declared.len(),
            self.declared.capacity(),
            new.classes.len(),
            4,
        );
        let mentions = vec_growth(
            self.mentions.len(),
            self.mentions.capacity(),
            classes.saturating_sub(self.mentions.len()),
            4,
        );
        // the individuals of assertions and their counts (roadmap item 1365)
        let asserted = vec_growth(
            self.rest.individuals.len(),
            self.rest.individuals.capacity(),
            new.individuals.len(),
            4,
        );
        let counts = vec_growth(
            self.individuals.len(),
            self.individuals.capacity(),
            individuals.saturating_sub(self.individuals.len()),
            4,
        );
        let removal = remove_scratch::<Vec<Ex>>(gone.disjoint.len())
            .max(remove_scratch::<Ex>(gone.classes.len()))
            .max(remove_scratch::<Ex>(gone.individuals.len()));
        // the stamps that count each class of an edit's axiom once
        let stamps = classes.saturating_mul(4);
        subs.saturating_add(disjoint)
            .saturating_add(declared)
            .saturating_add(mentions)
            .saturating_add(asserted)
            .saturating_add(counts)
            .saturating_add(removal)
            .saturating_add(stamps)
    }

    /// Takes the normalization `gone` of the removed axioms `removed` out of the
    /// state and adds the normalization `new` of the added axioms `added`, and gives
    /// whether an axiom of the edit names an individual. `None` when the state does not
    /// hold what the edit removes, the interner lacks a class or an individual of the
    /// edit, or the edit names an individual and the state's individual counts do not
    /// follow its axioms, after which the state is dropped. The work is linear in the
    /// edit, and in the kept disjointness sets and declared classes after the first one
    /// the edit removes. What it allocates is bounded by [`RetainedNorm::apply_bound`].
    pub fn apply(
        &mut self,
        gone: &Axioms,
        removed: &[&AxiomKind],
        new: &Axioms,
        added: &[&AxiomKind],
        it: &Interner,
        limits: &Limits,
    ) -> Result<Option<bool>, Error> {
        debug_assert!(class_only(gone) && class_only(new));
        let mut named = false;
        for (i, pair) in gone.subs.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            match self.subs.get_mut(pair) {
                Some(c) if *c > 1 => *c -= 1,
                Some(_) => {
                    self.subs.remove(pair);
                }
                None => return Ok(None),
            }
            self.sub_count -= 1;
        }
        let asserted_cap = self.rest.individuals.capacity();
        if !remove_last(&mut self.disjoint, &gone.disjoint, limits)?
            || !remove_last(&mut self.declared, &gone.classes, limits)?
            || !remove_last(&mut self.rest.individuals, &gone.individuals, limits)?
        {
            return Ok(None);
        }
        for d in &gone.disjoint {
            self.disjoint_elems -= d.len();
        }
        // the ordinal of the last edit axiom that named each class, so that an axiom
        // counts a class once however often it names it
        let mut stamps = vec![0u32; it.classes.len()];
        let mut ordinal = 0u32;
        for &k in removed {
            poll(limits)?;
            if !super::logical(k) {
                continue;
            }
            let Some(next) = ordinal.checked_add(1) else {
                return Ok(None);
            };
            ordinal = next;
            let (mut held, mut ind_held) = (true, true);
            let exact = self.individuals_exact;
            let counts = &mut self.individuals;
            let found = each_entity(
                k,
                it,
                limits,
                &mut |id| {
                    let id = id as usize;
                    if stamps[id] == ordinal {
                        return;
                    }
                    stamps[id] = ordinal;
                    match self.mentions.get_mut(id) {
                        Some(c) if *c > 0 => *c -= 1,
                        _ => held = false,
                    }
                },
                Some(&mut |id| {
                    named = true;
                    match counts.get_mut(id as usize) {
                        Some(c) if exact && *c > 0 => *c -= 1,
                        _ => ind_held = false,
                    }
                }),
            )?;
            if !found || !held || !ind_held {
                return Ok(None);
            }
        }
        for (i, &pair) in new.subs.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            match self.subs.get_mut(&pair) {
                Some(c) => *c += 1,
                None => {
                    self.subs.insert(pair, 1);
                }
            }
            self.sub_count += 1;
        }
        self.disjoint.reserve(new.disjoint.len());
        let mut work = 0usize;
        for d in &new.disjoint {
            self.disjoint_elems += d.len();
            self.disjoint.push(copy_set(d, &mut work, limits)?);
        }
        self.declared.extend(new.classes.iter().copied());
        // one growth to the interner's classes, which bounds every id of the edit
        if self.mentions.len() < it.classes.len() {
            self.mentions.resize(it.classes.len(), 0);
        }
        if self.individuals.len() < it.individuals.len() {
            self.individuals.resize(it.individuals.len(), 0);
        }
        self.rest.individuals.extend_from_slice(&new.individuals);
        // the bytes of the individuals of assertions follow their list
        self.rest_bytes = self
            .rest_bytes
            .saturating_sub(asserted_cap.saturating_mul(4))
            .saturating_add(self.rest.individuals.capacity().saturating_mul(4));
        for &k in added {
            poll(limits)?;
            if !super::logical(k) {
                continue;
            }
            let Some(next) = ordinal.checked_add(1) else {
                return Ok(None);
            };
            ordinal = next;
            let (mut held, mut ind_held) = (true, true);
            let exact = self.individuals_exact;
            let counts = &mut self.individuals;
            let found = each_entity(
                k,
                it,
                limits,
                &mut |id| {
                    let id = id as usize;
                    if stamps[id] == ordinal {
                        return;
                    }
                    stamps[id] = ordinal;
                    match self.mentions.get_mut(id) {
                        Some(c) => *c += 1,
                        None => held = false,
                    }
                },
                Some(&mut |id| {
                    named = true;
                    match counts
                        .get_mut(id as usize)
                        .filter(|_| exact)
                        .and_then(|c| c.checked_add(1).map(|n| (c, n)))
                    {
                        Some((c, n)) => *c = n,
                        None => ind_held = false,
                    }
                }),
            )?;
            if !found || !held || !ind_held {
                return Ok(None);
            }
        }
        Ok(Some(named))
    }

    /// Whether the retained state currently holds any role chain axioms.
    pub fn has_chains(&self) -> bool {
        !self.rest.chains.is_empty()
    }

    /// Whether the retained state currently holds any object property range axioms.
    pub fn has_ranges(&self) -> bool {
        !self.rest.ranges.is_empty()
    }

    /// An upper bound of the bytes that [`RetainedNorm::apply_additive`] allocates for a
    /// purely additive EL+ edit whose added axioms normalize to `new` (which may include
    /// role inclusions, role chains, reflexive roles, object property ranges, and keys).
    pub fn apply_additive_bound(&self, new: &Axioms, classes: usize, individuals: usize) -> usize {
        use super::index::{Key, Role};
        let empty = Axioms::default();
        let base = self.apply_bound(&empty, new, classes, individuals);
        let role_subs = vec_growth(
            self.rest.role_subs.len(),
            self.rest.role_subs.capacity(),
            new.role_subs.len(),
            std::mem::size_of::<(Role, Role)>(),
        );
        let chains = vec_growth(
            self.rest.chains.len(),
            self.rest.chains.capacity(),
            new.chains.len(),
            std::mem::size_of::<(Vec<Role>, Role)>(),
        )
        .saturating_add(
            new.chains
                .iter()
                .map(|(c, _)| c.len().saturating_mul(std::mem::size_of::<Role>()))
                .fold(0usize, usize::saturating_add),
        );
        let reflexive = vec_growth(
            self.rest.reflexive.len(),
            self.rest.reflexive.capacity(),
            new.reflexive.len(),
            std::mem::size_of::<Role>(),
        );
        let ranges = vec_growth(
            self.rest.ranges.len(),
            self.rest.ranges.capacity(),
            new.ranges.len(),
            std::mem::size_of::<(Role, Ex)>(),
        );
        let keys = vec_growth(
            self.rest.keys.len(),
            self.rest.keys.capacity(),
            new.keys.len(),
            std::mem::size_of::<Key>(),
        )
        .saturating_add(
            new.keys
                .iter()
                .map(|k| {
                    k.objects
                        .len()
                        .saturating_add(k.data.len())
                        .saturating_mul(std::mem::size_of::<Role>())
                })
                .fold(0usize, usize::saturating_add),
        );
        base.saturating_add(role_subs)
            .saturating_add(chains)
            .saturating_add(reflexive)
            .saturating_add(ranges)
            .saturating_add(keys)
    }

    /// Applies a purely additive EL+ edit (including role inclusions, role chains,
    /// reflexive roles, object property ranges, and keys) onto this retained state.
    /// Returns `Ok(Some(named_individual))` on success or `Ok(None)` if the state cannot
    /// absorb the edit cleanly.
    pub fn apply_additive(
        &mut self,
        new: &Axioms,
        added: &[&AxiomKind],
        it: &Interner,
        limits: &Limits,
    ) -> Result<Option<bool>, Error> {
        debug_assert!(additive_el_only(new));
        let mut named = false;
        let mut stamps = vec![0u32; it.classes.len()];
        let mut ordinal = 0u32;
        for (i, &pair) in new.subs.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            match self.subs.get_mut(&pair) {
                Some(c) => *c += 1,
                None => {
                    self.subs.insert(pair, 1);
                }
            }
            self.sub_count += 1;
        }
        self.disjoint.reserve(new.disjoint.len());
        let mut work = 0usize;
        for d in &new.disjoint {
            self.disjoint_elems += d.len();
            self.disjoint.push(copy_set(d, &mut work, limits)?);
        }
        self.declared.extend(new.classes.iter().copied());
        if self.mentions.len() < it.classes.len() {
            self.mentions.resize(it.classes.len(), 0);
        }
        if self.individuals.len() < it.individuals.len() {
            self.individuals.resize(it.individuals.len(), 0);
        }
        self.rest.individuals.extend_from_slice(&new.individuals);
        self.rest.role_subs.extend_from_slice(&new.role_subs);
        self.rest.chains.reserve(new.chains.len());
        for (i, (chain, sup)) in new.chains.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            self.rest.chains.push((chain.clone(), *sup));
        }
        self.rest.reflexive.extend_from_slice(&new.reflexive);
        self.rest.ranges.extend_from_slice(&new.ranges);
        self.rest.keys.reserve(new.keys.len());
        for (i, k) in new.keys.iter().enumerate() {
            if i.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            self.rest.keys.push(k.clone());
        }
        self.rest_bytes = self.rest.bytes();
        for &k in added {
            poll(limits)?;
            if !super::logical(k) {
                continue;
            }
            let Some(next) = ordinal.checked_add(1) else {
                return Ok(None);
            };
            ordinal = next;
            let (mut held, mut ind_held) = (true, true);
            let exact = self.individuals_exact;
            let counts = &mut self.individuals;
            let found = each_entity(
                k,
                it,
                limits,
                &mut |id| {
                    let id = id as usize;
                    if stamps[id] == ordinal {
                        return;
                    }
                    stamps[id] = ordinal;
                    match self.mentions.get_mut(id) {
                        Some(c) => *c += 1,
                        None => held = false,
                    }
                },
                Some(&mut |id| {
                    named = true;
                    match counts
                        .get_mut(id as usize)
                        .filter(|_| exact)
                        .and_then(|c| c.checked_add(1).map(|n| (c, n)))
                    {
                        Some((c, n)) => *c = n,
                        None => ind_held = false,
                    }
                }),
            )?;
            if !found || !held || !ind_held {
                return Ok(None);
            }
        }
        Ok(Some(named))
    }

    /// An upper estimate of the bytes of the [`Axioms`] that
    /// [`RetainedNorm::flatten`] gives, before the met classes are added.
    pub fn flat_bytes(&self) -> usize {
        self.subs_flat_bytes()
            .saturating_add(self.light_flat_bytes())
    }

    /// The bytes of the flattened inclusions vector alone.
    pub fn subs_flat_bytes(&self) -> usize {
        self.sub_count.saturating_mul(8)
    }

    /// The bytes of [`RetainedNorm::flatten_light`], omitting the inclusions vector.
    pub fn light_flat_bytes(&self) -> usize {
        self.rest_bytes
            .saturating_add(self.disjoint.len().saturating_mul(48))
            .saturating_add(self.disjoint_elems.saturating_mul(4))
            .saturating_add(self.declared.len().saturating_mul(4))
    }

    /// Populates `subs` with all held inclusions from `self.subs`, polling `limits`.
    pub fn flatten_subs(&self, subs: &mut Vec<(Ex, Ex)>, limits: &Limits) -> Result<(), Error> {
        subs.clear();
        subs.reserve_exact(self.sub_count);
        for (&pair, &c) in self.subs.iter() {
            for _ in 0..c {
                if subs.len().is_multiple_of(POLL_STEP) {
                    poll(limits)?;
                }
                subs.push(pair);
            }
        }
        Ok(())
    }

    /// Like [`RetainedNorm::flatten`], but leaves `ax.subs` empty when an in-place
    /// [`Index::patch`] will consume the delta directly without reading `ax.subs`.
    pub fn flatten_light(&self, it: &mut Interner, limits: &Limits) -> Result<Axioms, Error> {
        self.flatten_with_subs(false, it, limits)
    }

    /// The [`Axioms`] of the held axioms, before the met classes are added, and the
    /// interner's met classes and individuals, which it marks as a normalization of
    /// every held axiom does. The interner's met flags are cleared before.
    pub fn flatten(&self, it: &mut Interner, limits: &Limits) -> Result<Axioms, Error> {
        self.flatten_with_subs(true, it, limits)
    }

    fn flatten_with_subs(
        &self,
        include_subs: bool,
        it: &mut Interner,
        limits: &Limits,
    ) -> Result<Axioms, Error> {
        let mut subs = Vec::new();
        if include_subs {
            self.flatten_subs(&mut subs, limits)?;
        }
        let mut disjoint = Vec::with_capacity(self.disjoint.len());
        let mut work = 0usize;
        for d in &self.disjoint {
            disjoint.push(copy_set(d, &mut work, limits)?);
        }
        poll(limits)?;
        let r = &self.rest;
        let ax = Axioms {
            subs,
            disjoint,
            role_subs: r.role_subs.clone(),
            chains: r.chains.clone(),
            reflexive: r.reflexive.clone(),
            ranges: r.ranges.clone(),
            data_ranges: r.data_ranges.clone(),
            functional: r.functional.clone(),
            dt_ranges: r.dt_ranges.clone(),
            dt_disjoint: r.dt_disjoint.clone(),
            keys: r.keys.clone(),
            individuals: r.individuals.clone(),
            classes: self.declared.clone(),
            horn: None,
            dl: None,
        };
        poll(limits)?;
        for (id, &c) in self.mentions.iter().enumerate() {
            if id.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            if c > 0 {
                it.mark_met(id as u32);
            }
        }
        // the individuals that the held axioms name, which the interner's flags may not
        // reach when the edit interned one
        if it.met_individuals.len() < self.individuals.len() {
            it.met_individuals.resize(self.individuals.len(), false);
        }
        for (id, &c) in self.individuals.iter().enumerate() {
            if id.is_multiple_of(POLL_STEP) {
                poll(limits)?;
            }
            it.met_individuals[id] = c > 0;
        }
        Ok(ax)
    }

    /// Whether the held axioms give the inclusion `pair`.
    pub fn has_sub(&self, pair: (Ex, Ex)) -> bool {
        self.subs.contains_key(&pair)
    }

    /// The bytes the state holds, in constant time.
    pub fn bytes(&self) -> usize {
        self.subs
            .table_bytes()
            .saturating_add(self.disjoint.capacity().saturating_mul(24))
            .saturating_add(self.disjoint_elems.saturating_mul(4))
            .saturating_add(self.declared.capacity().saturating_mul(4))
            .saturating_add(self.rest_bytes)
            .saturating_add(self.mentions.capacity().saturating_mul(4))
            .saturating_add(self.individuals.capacity().saturating_mul(4))
    }

    /// The per-class mention counts, for tests that compare them with a fresh run.
    #[cfg(test)]
    pub fn mentions(&self) -> &[u32] {
        &self.mentions
    }

    /// The per-individual counts and whether they follow the held axioms, for tests
    /// that compare them with a fresh run.
    #[cfg(test)]
    pub fn individual_counts(&self) -> (&[u32], bool) {
        (&self.individuals, self.individuals_exact)
    }

    /// The table of inclusions, for tests of its byte count.
    #[cfg(test)]
    pub fn subs_table(&self) -> (usize, usize) {
        (self.subs.len(), self.subs.table_bytes())
    }
}
