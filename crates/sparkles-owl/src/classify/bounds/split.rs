//! A split upper bound, for an ontology with an at-most restriction of two or more.
//!
//! An upper bound of [`super`] strengthens `≤n R.F` to `≤1 R.F`, so a class with an exact
//! cardinality of two is empty in every such bound, and so is each class that reaches
//! one through existential restrictions. No Horn ontology entails an at-most restriction
//! of two beside an at-least restriction of two on a satisfiable class, since its models
//! are closed under products, in which an element with two successors has four. The
//! bound of this module is therefore not an ontology that entails `O`. Like a guarded
//! bound it is a Horn ontology `U` whose models hold a model of `O` with the same named
//! types at the elements that are read.
//!
//! *Parts.* A slot is a pair of a property `R` and a filler `F` that is a named class or
//! absent, with the least `n` of the at-most restrictions `≤n R.F`, `n ≥ 2`, that stand
//! in a positive position. A slot has fresh classes `W1 … Wn`, its parts, which are
//! pairwise disjoint. Each such restriction becomes `≤1 R.(F ⊓ W1) ⊓ … ⊓ ≤1 R.(F ⊓ Wn)`,
//! so an element has at most `n` successors in `F` once each of them is in a part.
//!
//! *Marks.* The class `made` holds the elements that take the first part of every slot:
//! `F ⊓ made ⊑ W1`. An at-least restriction `≥m R.F` of a slot with `2 ≤ m ≤ n` in a
//! positive position becomes `∃R.(F ⊓ W1 ⊓ made) ⊓ ∃R.(F ⊓ W2 ⊓ rest) ⊓ … ⊓
//! ∃R.(F ⊓ Wm ⊓ rest)`, so its later witnesses take the later parts and are not in
//! `made`. `rest` is a class of the slot. For another slot over the same property whose
//! filler the lower bound proves above or below `F`, a later witness takes the part of
//! the same number, by `F' ⊓ Wk ⊑ Wk'`, and for any other slot it takes the first part,
//! by `rest ⊑ first'` and `F' ⊓ first' ⊑ W1'`. Every other element is in `made`:
//!
//! - a named class that the lower bound does not prove above the filler of a slot is
//!   below `made`, by an axiom of the bound,
//! - a class above such a filler, which a later witness is in, has a probe `X° ⊑ X ⊓
//!   made`, and a restriction that makes an element of the class makes one of the probe,
//! - any other filler of a restriction that makes an element has `made` beside it,
//!   unless one of its conjuncts is a class below `made`,
//! - each individual is asserted in `made`.
//!
//! *Counted definitions.* An inclusion `B ⊓ ≥m R.D ⊓ ≤n R.D ⊑ X` in a named class, such
//! as one half of `X ≡ B ⊓ =2 R.D`, reads in an upper bound of [`super`] as
//! `B ⊓ ∃R.D ⊑ X`, which puts every element of `B` with one successor into `X`. The
//! split bound states instead `B ⊓ Q ⊓ ∃R.D ⊑ ≥(n+1) R.D` for a fresh guard class `Q`
//! of the inclusion, and `B ⊓ Q' ⊑ ≤1 R.D` for a second guard when `m` is two. An
//! element of a guard then has more or fewer successors than the inclusion counts, and
//! an element outside both must be in `X`. A class that the lower bound proves below
//! `X` needs no guard. A class below one with an at-most restriction of a slot over the
//! same property and a filler above `D`, which cannot take more successors, takes the
//! second guard, and any other class the first. A class takes its guard by an axiom
//! when no class below it in the lower bound is below `X` or takes the other guard. Any
//! other class takes the guard on its probe and where a restriction makes an element
//! of it, as it takes `made`.
//!
//! *Guarded unions.* An inclusion `B ⊑ D1 ⊔ … ⊔ Dk` in a union of named classes is
//! guarded the same way, as `B ⊓ Q ⊑ D`, for the disjunct `D` of the bound's pick. A
//! class that the lower bound proves below a disjunct needs no guard, so an element of
//! one disjunct is not sent to another, which a bound of [`super`] does to every
//! element of `B`.
//!
//! *Why it is an upper bound.* `U` holds the last lower bound, so every model of `U`
//! is a model of it. Let `M` be a model of `U`. Choose a witness for each existential
//! and at-least restriction in a positive position at each element, and let `M*` be the
//! part of `M` that the individuals and a given element of a probe, or of a class
//! without one, reach through chosen witnesses. `U` has no universal or at-most
//! restriction in a negative position, which the bound declines, so `M*` is a model of
//! `U` as it is for a guarded bound. Every element of `M*` is an individual, the given
//! element or a chosen witness. So for each slot it is in `made`, in a later part of the
//! slot, or a later witness of another slot, and in each case it is in a part of the
//! slot when it is in the slot's filler. An element under a rewritten restriction with
//! `n + 1` successors in the filler would have two in one part, which
//! `≤1 R.(F ⊓ Wk)` excludes, and the parts are disjoint, so the witnesses of a
//! rewritten at-least restriction differ. For each guarded inclusion every element of
//! `M*` is in a guard or in a class that the lower bound proves below a head, and so in
//! the head. An element of a guard has in `M*` more successors than `n`, its chosen
//! witnesses, or at most one, or it is in the disjunct picked. So `M*` is a model of
//! `O`: a consistent `U` in which the probe of `owl:Thing` is satisfiable proves `O`
//! consistent, every named type of an individual in `O` is one in `U`, and every named
//! class above `X` in `O` is above the probe of `X` in `U`, or above `X` itself when it
//! has none.
use super::super::taxonomy::NameIndex;
use super::*;
use std::collections::BTreeMap;

/// The most successors that a split at-most restriction allows.
const PARTS: u32 = 8;
/// The most slots of one bound, which have an axiom for each pair of them.
const SLOTS: usize = 1 << 8;
/// The most inclusions that a bound guards.
const GUARDED: usize = 1 << 10;
/// The split bounds of an ontology with a guarded union, each with its own order of the
/// classes that share unions.
pub(super) const COVERS: usize = 8;
/// The most conjuncts on the left of a counted definition and disjuncts of a union.
const CONJUNCTS: usize = 64;

// The guard, proxy and span names have a fixed prefix and at most two
// zone indices. Include the allocation overlap while formatting them.
const MARK_BYTES: usize = 4 * (guarded::OURS.len() + 2 * usize::BITS as usize);

fn ours(name: std::fmt::Arguments<'_>) -> C {
    C::Class(Class::new(format!("{}{name}", guarded::OURS)))
}

fn part(a: usize, k: u32) -> C {
    ours(format_args!("s{a}.{k}"))
}

/// The class of the elements that take the first part of every slot.
fn made() -> C {
    ours(format_args!("m"))
}

/// The class of the elements that take both `made()` and `span(0, count)`.
fn all_marks() -> C {
    ours(format_args!("a"))
}

/// The proxy class for the domain or range of guarded domain/range union `c`, so the
/// domain/range restriction stays a top-level Horn axiom and unfolds through inverse
/// role chains before intersecting with the union's guard.
fn dom_proxy(c: usize) -> C {
    ours(format_args!("d{c}"))
}

/// The class of the elements that take the first part of slot `a`.
fn first(a: usize) -> C {
    ours(format_args!("f{a}"))
}

/// The class of the later witnesses of slot `a`.
fn rest(a: usize) -> C {
    ours(format_args!("r{a}"))
}

/// The guard of counted definition `c` whose elements have more successors than the
/// definition counts, or with `few` one at most.
fn guard(c: usize, few: bool) -> C {
    if few {
        ours(format_args!("l{c}"))
    } else {
        ours(format_args!("q{c}"))
    }
}

/// The root-only alternate guard of guarded union zone `c`, attached exclusively to the
/// probes of open classes while existential fillers and individuals keep the default pick.
fn root_guard(c: usize) -> C {
    ours(format_args!("ra{c}"))
}

/// The default-pick probe of a class that is an open node or an ancestor of one, used as
/// the existential filler so fillers never inherit a root-only alternate guard.
fn fill_probe(k: &Class) -> C {
    ours(format_args!("fp:{}", k.as_str()))
}

/// Specification for hierarchy-consistent union rotation.
#[derive(Clone, Copy)]
pub(super) struct RotSpec<'a> {
    pub(super) rot: usize,
    pub(super) tax: &'a Taxonomy,
    pub(super) rows: &'a Closure,
    /// Optional per-clause mask: when `Some(mask)`, only clauses with `mask[c]` rotate;
    /// other clauses keep their default `pick`/`shun` choice.
    pub(super) active: Option<&'a [bool]>,
}

/// How a root-only alternate split selects the alternate disjunct for `root_guard(z)`.
#[derive(Clone, Copy)]
pub(super) enum RootAltPick<'a> {
    /// Shun the given lower-bound nodes under `best_pick`.
    Shun(&'a Taxonomy, &'a Closure, &'a [u64]),
    /// Coherently rotate every union's group order by `rot` places, aligning descendant
    /// unions with their ancestor unions in the lower-bound taxonomy.
    Rot(RotSpec<'a>),
}

/// Configuration for a root-only alternate split bound: open classes test an alternate
/// shunned disjunct via `root_guard(z)` on their own probes while every existential filler
/// and individual keeps the safe default pick via `fill_probe` and default guards.
pub(super) struct RootAlt {
    /// For each zone in `plain.zones`, whether the root-only shunned pick differs from
    /// the default pick.
    pub(super) alt_zones: Vec<bool>,
    /// For each node in `plain.tax`, whether it is an open node tested with `root_guard`.
    pub(super) open_nodes: Vec<bool>,
    /// For each node in `plain.tax`, whether it is in `open_nodes` or an ancestor of one.
    pub(super) open_ancestors: Vec<bool>,
}

/// The class of the elements that take the default guard of each guarded inclusion
/// from `lo` up to `hi`.
fn span(lo: usize, hi: usize) -> C {
    ours(format_args!("q{lo}-{hi}"))
}

/// The spans that hold `c` when `0..count` is halved down to single inclusions.
fn spans_of(c: usize, count: usize) -> impl Iterator<Item = (usize, usize)> {
    std::iter::successors(Some((0, count)), move |&(lo, hi)| {
        if hi - lo <= 1 {
            return None;
        }
        let mid = lo + (hi - lo) / 2;
        Some(if c < mid { (lo, mid) } else { (mid, hi) })
    })
}

/// The largest spans of the same halving that hold only inclusions of `wants`.
fn spans(lo: usize, hi: usize, wants: &[bool], out: &mut Vec<C>) {
    if lo >= hi {
        return;
    }
    if wants[lo..hi].iter().all(|&w| w) {
        out.push(span(lo, hi));
        return;
    }
    if hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        spans(lo, mid, wants, out);
        spans(mid, hi, wants, out);
    }
}

fn probe(k: &Class) -> C {
    C::Class(Class::new(guarded::probe(k.as_str())))
}

fn and(cs: impl IntoIterator<Item = C>) -> C {
    let mut set: BTreeSet<C> = BTreeSet::new();
    for c in cs {
        match c {
            C::ObjectIntersectionOf(inner) => set.extend(inner),
            c if is(&c, crate::vocab::OWL_THING) => {}
            c => {
                set.insert(c);
            }
        }
    }
    match set.len() {
        0 => thing(),
        1 => set.pop_first().unwrap_or_else(thing),
        _ => C::ObjectIntersectionOf(set),
    }
}

/// The class of a filler that a slot takes: a named class, with `owl:Thing` for none.
fn filler_iri(f: &Option<Box<C>>) -> Option<&str> {
    match f.as_deref() {
        None => Some(crate::vocab::OWL_THING),
        Some(C::Class(k)) if k.as_str() != crate::vocab::OWL_NOTHING => Some(k.as_str()),
        _ => None,
    }
}

fn named(f: &Option<Box<C>>) -> Option<Class> {
    filler_iri(f).map(Class::new)
}

struct Slot {
    property: ObjectPropertyExpression,
    filler: Class,
    /// the least number that an at-most restriction of the slot allows
    parts: u32,
    /// the named classes that an axiom places below a restriction of the slot
    holders: Vec<Class>,
    /// whether a restriction of the slot stands where no named class is its holder
    open: bool,
}

/// The slots: the at-most restrictions of two or more over one property and one named
/// filler in a positive position.
#[derive(Default)]
pub(super) struct Slots {
    list: Vec<Slot>,
    // Sorted slot numbers permit borrowed lookups without copying either IRI.
    index: Vec<usize>,
}

impl Slots {
    pub(super) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    fn position(&self, p: &ObjectPropertyExpression, name: &str) -> Result<usize, usize> {
        self.index.binary_search_by(|&a| {
            let slot = &self.list[a];
            slot.property
                .cmp(p)
                .then_with(|| slot.filler.as_str().cmp(name))
        })
    }

    fn of(&self, p: &ObjectPropertyExpression, f: &Option<Box<C>>) -> Option<(usize, u32)> {
        // Lookup is also used by the allocation-free marking preflight.
        let a = self.index[self.position(p, filler_iri(f)?).ok()?];
        Some((a, self.list[a].parts))
    }

    fn filler(&self, a: usize) -> C {
        C::Class(self.list[a].filler.clone())
    }
}

/// A counted definition `⊓rest ⊓ ≥least R.F ⊓ ≤most R.F ⊑ head`.
struct Count<'a> {
    head: &'a Class,
    rest: Vec<&'a C>,
    property: &'a ObjectPropertyExpression,
    filler: &'a Option<Box<C>>,
    least: u32,
    most: Option<u32>,
}

impl Count<'_> {
    /// More successors than the definition counts, when it counts at most some.
    fn more(&self) -> Option<u32> {
        self.most.filter(|&most| most < PARTS).map(|most| most + 1)
    }

    /// One successor at most, when the definition counts two or more.
    fn few(&self) -> bool {
        self.least == 2
    }
}

/// Reads `l ⊑ r` as a counted definition, or `None` for an inclusion of another form.
fn counted<'a>(l: &'a C, r: &'a C) -> Option<Count<'a>> {
    let C::Class(head) = r else { return None };
    if matches!(l, C::Class(_)) {
        return None;
    }
    if matches!(
        head.as_str(),
        crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
    ) || guarded::ours(head.as_str())
    {
        return None;
    }
    let mut conjuncts: Vec<&C> = Vec::new();
    let mut stack = vec![l];
    while let Some(e) = stack.pop() {
        match e {
            C::ObjectIntersectionOf(cs) => stack.extend(cs.iter()),
            e => conjuncts.push(e),
        }
        if conjuncts.len() + stack.len() > CONJUNCTS {
            return None;
        }
    }
    // the first counted conjunct in the order of the expressions is taken
    conjuncts.sort();
    let at = conjuncts.iter().position(|e| {
        matches!(
            e,
            C::ObjectExactCardinality(n, ..) if *n >= 1
        ) || matches!(
            e,
            C::ObjectMinCardinality(n, ..) if *n >= 2
        )
    })?;
    let (property, filler, least, mut most) = match conjuncts.remove(at) {
        C::ObjectExactCardinality(n, p, f) => (p, f, *n, Some(*n)),
        C::ObjectMinCardinality(n, p, f) => (p, f, *n, None),
        _ => return None,
    };
    if most.is_none()
        && let Some(at) = conjuncts.iter().position(|e| {
            matches!(e, C::ObjectMaxCardinality(n, p, f)
                if *n >= least && p == property && f == filler)
        })
        && let C::ObjectMaxCardinality(n, ..) = conjuncts.remove(at)
    {
        most = Some(*n);
    }
    let count = Count {
        head,
        rest: conjuncts,
        property,
        filler,
        least,
        most,
    };
    (count.more().is_some() || count.few()).then_some(count)
}

/// The disjuncts of a union of two or more named classes.
fn cover(r: &C) -> Option<&BTreeSet<C>> {
    let C::ObjectUnionOf(cs) = r else { return None };
    ((2..=CONJUNCTS).contains(&cs.len())
        && cs.iter().all(|c| {
            matches!(c, C::Class(k)
            if !matches!(k.as_str(), crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING)
                && !guarded::ours(k.as_str()))
        }))
    .then_some(cs)
}

/// Admission precedes both the backing buffer and the class IRI copies.
fn cover_classes(cs: &BTreeSet<C>, s: &Scratch<'_>) -> Result<Vec<Class>, Error> {
    let mut classes = Vec::new();
    s.reserve(&mut classes, cs.len())?;
    for c in cs {
        if let C::Class(k) = c {
            s.grow(k.as_str().len())?;
            classes.push(k.clone());
        }
    }
    Ok(classes)
}

/// The disjuncts of a union of two or more Horn-positive named classes or simple
/// existentials `∃q.F` (with at least one existential disjunct, since pure named unions
/// use [`cover`]).
fn mixed_cover(r: &C) -> Option<Vec<C>> {
    let C::ObjectUnionOf(cs) = r else { return None };
    if !(2..=CONJUNCTS).contains(&cs.len()) {
        return None;
    }
    let mut has_exist = false;
    for c in cs {
        match c {
            C::Class(k)
                if !matches!(
                    k.as_str(),
                    crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                ) && !guarded::ours(k.as_str()) => {}
            C::ObjectSomeValuesFrom(_, f) => match f.as_ref() {
                C::Class(k)
                    if !matches!(
                        k.as_str(),
                        crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                    ) && !guarded::ours(k.as_str()) =>
                {
                    has_exist = true;
                }
                _ => return None,
            },
            _ => return None,
        }
    }
    has_exist.then(|| cs.iter().cloned().collect())
}

/// The named individuals of an enumeration of two or more named individuals.
fn enum_cover(r: &C) -> Option<Vec<&NamedIndividual>> {
    let C::ObjectOneOf(is) = r else { return None };
    if !(2..=CONJUNCTS).contains(&is.len()) {
        return None;
    }
    is.iter()
        .map(|i| match i {
            Individual::Named(n) => Some(n),
            Individual::Anonymous(_) => None,
        })
        .collect()
}

/// What the bound keeps of a guarded inclusion: a counted definition, an inclusion in
/// a union of named classes, or an inclusion in an enumeration of named individuals.
pub(super) struct Head {
    /// the classes whose elements satisfy the inclusion: the head of a counted
    /// definition, or the disjuncts of a union
    classes: Vec<Class>,
    /// the disjunct expressions of a mixed guarded union (named classes and simple
    /// existentials `∃q.F`), empty for pure named unions
    exprs: Vec<C>,
    /// the named individuals of a guarded enumeration `L ⊑ {i1, ..., ik}`
    members: Vec<NamedIndividual>,
    /// the named class conjuncts of the left side of a guarded union, which every
    /// element that triggers the union must hold
    lhs: Vec<Class>,
    /// the property that a counted definition counts over and the named class that it
    /// counts successors in, `owl:Thing` for all
    counted: Option<(ObjectPropertyExpression, Option<Class>)>,
    /// whether an element of a guard can take more successors, or a disjunct
    more: bool,
    /// whether an element of a guard can take one successor at most
    few: bool,
    /// for each disjunct of a union, its place among the classes that share a union
    /// with it through any number of unions, and how many those are
    places: Vec<(usize, usize)>,
    /// phase-breaking group id for disjoint union components (bit 0 separates domain/range
    /// unions from class-inclusion unions; upper bits index disjoint connected components)
    group_id: usize,
}

/// The named class conjuncts at the top level of an inclusion's left side.
fn named_conjuncts(l: &C, s: &Scratch<'_>) -> Result<Vec<Class>, Error> {
    let mut out = Vec::new();
    let mut held = Held::new(s.meter);
    let mut stack = Vec::new();
    held.push_vec(&mut stack, l, s)?;
    let mut steps = 0;
    while let Some(e) = stack.pop() {
        steps += 1;
        if steps > CONJUNCTS {
            break;
        }
        match e {
            C::ObjectIntersectionOf(cs) => {
                // Only the next CONJUNCTS visits can contribute a name.
                for c in cs.iter().rev().take(CONJUNCTS - steps).rev() {
                    held.push_vec(&mut stack, c, s)?;
                }
            }
            C::Class(k) if k.as_str() != crate::vocab::OWL_THING && !guarded::ours(k.as_str()) => {
                s.grow(k.as_str().len())?;
                s.reserve(&mut out, 1)?;
                out.push(k.clone());
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The scorer counts the class itself and its strict lower-bound ancestors.
/// Unmapped names cost nothing and bottom loses to any usable alternative.
fn shun_hits<'a>(
    class: &Class,
    tax: &Taxonomy,
    rows: &'a Closure,
) -> Option<impl Iterator<Item = u32> + 'a> {
    let node = tax.node_of(class);
    if node == Some(rows.bottom as usize) {
        return None;
    }
    Some(
        node.into_iter()
            .flat_map(move |x| std::iter::once(x as u32).chain(rows.above[x].iter().copied())),
    )
}

pub(super) fn shunned(bits: &[u64], id: u32) -> bool {
    bits.get(id as usize / 64)
        .is_some_and(|w| w & (1 << (id % 64)) != 0)
}

fn shun_score(class: &Class, shun: Option<(&Taxonomy, &Closure, &[u64])>) -> usize {
    let Some((tax, rows, bits)) = shun else {
        return 0;
    };
    shun_hits(class, tax, rows).map_or(usize::MAX, |hits| {
        hits.filter(|&id| shunned(bits, id)).count()
    })
}

#[derive(Default)]
struct Target {
    pairs: usize,
    // One entry per affected head, in head order.
    hits: Vec<(usize, u64)>,
}

/// Build a preference only. The guarded builder still makes every actual choice.
/// With no heads supplied, keep the single-target fallback for other ledgers.
pub(super) fn select_targets(
    heads: Option<&[Head]>,
    tax: &Taxonomy,
    rows: &Closure,
    cap: &Cap,
    tried: &[u64],
    mask: &mut [u64],
    s: &Scratch<'_>,
) -> Result<bool, ScanStop> {
    let mut held = Held::new(s.meter);
    let mut targets = FxHashMap::<u32, Target>::default();
    for (x, extra) in cap.extras.iter().enumerate() {
        s.scan_step()?;
        if x == rows.bottom as usize || tax.node(x).classes.is_empty() {
            continue;
        }
        if let Some(extra) = extra {
            for &id in extra {
                s.scan_step()?;
                held.map_entry(&mut targets, id, s)?.pairs += 1;
            }
        }
    }
    let mut order = Vec::new();
    held.reserve_vec(&mut order, targets.len(), s)?;
    for (&id, t) in &targets {
        s.scan_step()?;
        order.push((shunned(tried, id), std::cmp::Reverse(t.pairs), id));
    }
    dl_rules::sort_polled(&mut order, &mut |n| {
        if s.spend_with_poll_interval(n, 32)? {
            Ok(())
        } else {
            Err(ScanStop::Over)
        }
    })?;
    let Some(&(false, _, first)) = order.first() else {
        return Ok(false);
    };
    let Some(heads) = heads else {
        mask[first as usize / 64] |= 1 << (first % 64);
        return Ok(true);
    };

    // cover and mixed_cover cap arity at CONJUNCTS. An existential in a
    // mixed head always has score zero, so that head cannot force a hit.
    const { assert!(CONJUNCTS <= u64::BITS as usize) };
    let mut free = Vec::new();
    held.reserve_vec(&mut free, heads.len(), s)?;
    for (h, head) in heads.iter().enumerate() {
        s.scan_step()?;
        let mut choices = 0;
        if head.counted.is_none() && head.exprs.is_empty() {
            for (i, class) in head.classes.iter().enumerate() {
                s.scan_step()?;
                let Some(hits) = shun_hits(class, tax, rows) else {
                    continue;
                };
                let bit = 1u64 << i;
                choices |= bit;
                for id in hits {
                    s.scan_step()?;
                    let Some(t) = targets.get_mut(&id) else {
                        continue;
                    };
                    if let Some((last, bits)) = t.hits.last_mut()
                        && *last == h
                    {
                        *bits |= bit;
                    } else {
                        held.push_vec(&mut t.hits, (h, bit), s)?;
                    }
                }
            }
        }
        free.push(choices);
    }
    // A target above every alternative adds the same cost to each. Remove
    // those constants before any admission shrinks the free sets.
    let mut mixed = 0;
    for t in targets.values_mut() {
        if !s.spend_with_poll_interval(1 + t.hits.len(), 32)? {
            return Err(ScanStop::Over);
        }
        t.hits.retain(|&(h, bits)| bits != free[h]);
        mixed += usize::from(!t.hits.is_empty());
    }
    if mixed < 2 && tried.iter().all(|&w| w == 0) {
        return Ok(false);
    }
    for (_, _, id) in order {
        let hits = &targets[&id].hits;
        if !s.spend_with_poll_interval(1 + 2 * hits.len(), 32)? {
            return Err(ScanStop::Over);
        }
        // Test the entire intersection before committing any constraint.
        // Pairwise compatibility alone fails for three singleton hits on a triple.
        if hits.iter().all(|&(h, bits)| free[h] & !bits != 0) {
            for &(h, bits) in hits {
                free[h] &= !bits;
            }
            mask[id as usize / 64] |= 1 << (id % 64);
        }
    }
    Ok(true)
}

impl Head {
    /// The disjunct of a union that the bound of `pick` takes: the first from a place
    /// that moves with the pick, counting up for an even pick and down for an odd one.
    /// Every union of classes that share unions then takes the first class in one
    /// order of them all, so a disjunct that an element was given is the disjunct of
    /// every other union that holds it and no class before it. When `shun` is given, a
    /// disjunct that the lower bound does not place below any shunned node is preferred.
    fn chosen(&self, pick: usize, shun: Option<(&Taxonomy, &Closure, &[u64])>) -> Option<&Class> {
        let eff_pick = if pick < 2 {
            pick
        } else {
            let round = (pick - 2) / 2;
            let flip = (pick - 2) % 2;
            let parity = ((self.group_id >> (round % 16)) & 1) ^ flip;
            let rot = round + (self.group_id >> 1);
            (rot << 1) | parity
        };
        let key = |&(place, size): &(usize, usize)| {
            let size = size.max(1);
            let from = (eff_pick / 2) * size / (COVERS / 2).max(1) % size;
            if eff_pick.is_multiple_of(2) {
                (place + size - from) % size
            } else {
                (from + 2 * size - 1 - place) % size
            }
        };
        let at = (0..self.places.len())
            .min_by_key(|&i| (shun_score(&self.classes[i], shun), key(&self.places[i])))?;
        self.classes.get(at)
    }

    /// The largest connected group size (or mixed-expression arity) of this union head.
    pub(super) fn group_size(&self) -> usize {
        self.places
            .iter()
            .map(|&(_, sz)| sz)
            .max()
            .unwrap_or(0)
            .max(self.exprs.len())
    }

    /// Coherently selects a disjunct by rotating the shared group order by `rot` places.
    fn chosen_rot(&self, rot: usize) -> Option<&Class> {
        let at = (0..self.places.len()).min_by_key(|&i| {
            let (place, size) = self.places[i];
            let size = size.max(1);
            (place + size - (rot % size)) % size
        })?;
        self.classes.get(at)
    }

    /// The disjunct expression of a mixed guarded union that the bound of `pick` takes.
    fn chosen_expr(&self, pick: usize, shun: Option<(&Taxonomy, &Closure, &[u64])>) -> Option<&C> {
        let len = self.exprs.len();
        if len == 0 {
            return None;
        }
        let shunned = |c: &C| match c {
            C::Class(k) => shun_score(k, shun),
            _ => 0,
        };
        let eff_pick = if pick < 2 {
            pick
        } else {
            let round = (pick - 2) / 2;
            let flip = (pick - 2) % 2;
            let parity = ((self.group_id >> (round % 16)) & 1) ^ flip;
            if len == 2 {
                parity
            } else {
                (round + (self.group_id >> 1) + parity) % len
            }
        };
        let at = (0..len)
            .min_by_key(|&i| (shunned(&self.exprs[i]), (i + len - (eff_pick % len)) % len))?;
        self.exprs.get(at)
    }

    fn chosen_expr_rot(&self, rot: usize) -> Option<&C> {
        let len = self.exprs.len();
        if len == 0 {
            return None;
        }
        self.exprs.get(rot % len)
    }

    /// The named individual of a guarded enumeration that the bound of `pick` takes.
    fn chosen_member(&self, pick: usize) -> Option<&NamedIndividual> {
        let len = self.members.len();
        if len == 0 {
            return None;
        }
        let at = match pick {
            0 => 0,
            1 => len - 1,
            _ => (pick * (len / 2).max(1) + pick) % len,
        };
        self.members.get(at)
    }
}

/// The inclusions that an axiom between classes states, as an upper bound reads them.
fn inclusions(ax: &K) -> Option<impl Iterator<Item = (&C, &C)>> {
    let (one, cycle, mut prev) = match ax {
        K::SubClassOf(l, r) => (Some((l, r)), None, l),
        K::EquivalentClasses(cs) => (None, Some(cs), cs.last()?),
        _ => return None,
    };
    Some(
        one.into_iter().chain(
            cycle
                .into_iter()
                .flatten()
                .map(move |c| (std::mem::replace(&mut prev, c), c)),
        ),
    )
}

/// What the bound reads from the lower bound's taxonomy for one guarded inclusion.
struct Zone {
    /// the nodes below a head, sorted, whose classes need no guard
    below: Vec<u32>,
    /// indices in `individuals` of named individuals that satisfy a guarded enumeration
    /// directly and therefore take no guard
    below_inds: Vec<usize>,
    /// the nodes whose classes take the guard of one successor at most, sorted: those
    /// below a class with an at-most restriction over what the definition counts
    few: Vec<u32>,
    /// whether every node takes the guard of one successor at most
    all_few: bool,
    /// the nodes whose classes take no guard by an axiom, sorted: those with a node
    /// below them that is below a head or takes the other guard
    open: Vec<u32>,
}

impl Zone {
    fn below(&self, x: usize) -> bool {
        self.below.binary_search(&(x as u32)).is_ok()
    }

    fn few(&self, x: usize) -> bool {
        self.all_few || self.few.binary_search(&(x as u32)).is_ok()
    }

    /// Which guard the classes of a node take, `true` for one successor at most, or
    /// `None` below a head.
    fn needs(&self, x: usize) -> Option<bool> {
        (!self.below(x)).then(|| self.few(x))
    }

    /// The guard that an axiom places the classes of a node below.
    fn stated(&self, x: usize) -> Option<bool> {
        self.needs(x)
            .filter(|_| self.open.binary_search(&(x as u32)).is_err())
    }
}

// A property is owned by the slot and shared by all its holder/filler pairs.
type ExtraParts<'a> =
    FxHashMap<&'a ObjectPropertyExpression, FxHashMap<(usize, usize), (usize, u32)>>;

/// What the bound reads from the lower bound's taxonomy: the classes that take a mark
/// from an axiom, and those that take it on a probe.
pub(super) struct Plain<'a> {
    tax: &'a Taxonomy,
    bottom: usize,
    /// whether each node is above the filler of a slot, so that its classes are not
    /// below `made`
    above: Vec<bool>,
    /// one for each non-isolated guarded inclusion
    zones: Vec<Zone>,
    /// maps each clause index in `0..heads.len()` to its index in `zones`, or `None` when
    /// the clause is an isolated pure-union definition handled directly on `probe(lhs)`
    zone_of_clause: Vec<Option<usize>>,
    /// for each clause index in `0..heads.len()`, `Some(lhs)` when the clause is an
    /// isolated pure-union definition `lhs ⊑ D1 ⊔ … ⊔ Dk` whose LHS never appears in any
    /// other ontology axiom outside its own definition
    isolated_lhs: Vec<Option<Class>>,
    /// whether the classes of a node take the default guard of every guarded inclusion
    /// by an axiom
    quiet: Vec<bool>,
    /// whether the classes of a node have a probe
    probed: Vec<bool>,
    passive: Vec<bool>,
    // Built after isolation and scoped to this immutable lower quotient.
    recipes: Vec<Recipe>,
    real: Vec<bool>,
    /// for each pair of slots, whether a later witness of the first takes the part of
    /// the same number in the second
    aligned: Vec<bool>,
    /// for a class below a slot holder with multiple positive existentials over that
    /// slot's property and fillers below the slot's filler, maps `(holder_node, property,
    /// filler_node)` to `(slot_idx, part_k)` for later parts `k >= 2`
    extra_parts: ExtraParts<'a>,
    /// When every slot property and all of its sub-properties are forward-only (no
    /// inverses, symmetry, reflexivity, chains into the slot, nominals, keys, or shared
    /// non-slot counting), `Some(r_slot_in)` holds the sub-property closure of the slot
    /// properties so `made()` is attached only to `r_slot_in` existential/assertion sites
    /// instead of every class, existential, and individual in the ontology.
    made_roles: Option<FxHashSet<ObjectPropertyExpression>>,
    /// the names of the lower bound's classes, when the taxonomy is long enough for the
    /// marks of every axiom to pay for a table and the meter admits one
    names: Option<NameIndex>,
}

#[derive(Clone, Copy, Default)]
struct Recipe {
    made: bool,
    full_span: bool,
    probe: Guards,
    stated: Guards,
}

/// One bit per zone. Larger sets retain the unrestricted marking walk.
/// Emit non-default guards in zone order before compressing default spans.
#[derive(Clone, Copy, Default)]
struct Guards {
    default: u32,
    other: u32,
}

impl Guards {
    const WIDTH: usize = u32::BITS as usize;

    fn add(&mut self, z: usize, default: bool) {
        if default {
            self.default |= 1 << z;
        } else {
            self.other |= 1 << z;
        }
    }

    fn emit(self, zones: &[Zone], out: &mut Vec<C>) {
        let mut bits = self.other;
        while bits != 0 {
            let z = bits.trailing_zeros() as usize;
            out.push(guard(z, !zones[z].all_few));
            bits &= bits - 1;
        }
        if self.default != 0 {
            let wants: [bool; Self::WIDTH] = std::array::from_fn(|z| self.default & (1 << z) != 0);
            spans(0, zones.len(), &wants, out);
        }
    }
}

impl Plain<'_> {
    /// Default marks depend only on the frozen quotient and zones.
    /// Re-evaluate that part whenever the pick can withdraw a parent mark.
    pub(super) fn prepare_groups(&mut self, s: &Scratch<'_>) -> Result<bool, Error> {
        let nodes = self.tax.nodes();
        let mut held = Held::new(s.meter);
        if held
            .grow(
                nodes
                    .len()
                    .saturating_mul(size_of::<Recipe>() + size_of::<bool>()),
                s,
            )
            .is_err()
        {
            return Ok(true);
        }
        let small = self.zones.len() <= Guards::WIDTH;
        for (x, node) in nodes.iter().enumerate() {
            let mut work = 1usize
                .saturating_add(node.parents.len())
                .saturating_add(node.classes.len());
            if small && !self.quiet[x] {
                work = work.saturating_add(
                    self.zones
                        .len()
                        .saturating_mul(node.parents.len().saturating_add(1)),
                );
            }
            if !s.spend_with_poll_interval(work, 64)? {
                return Ok(false);
            }
        }
        let mut real = vec![false; nodes.len()];
        let mut recipes = vec![Recipe::default(); nodes.len()];
        let limits = s.limits;
        fill_rows(&mut real, limits, MIN_CLASSES, |x, slot| {
            let mut scan = TerminologyScan { limits, steps: 0 };
            if x != self.bottom && !self.passive(x) {
                for c in &nodes[x].classes {
                    scan.step()?;
                    if !guarded::ours(c.as_str()) && c.as_str() != crate::vocab::OWL_THING {
                        *slot = true;
                        break;
                    }
                }
            }
            Ok(())
        })?;
        fill_rows(&mut recipes, limits, MIN_CLASSES, |x, r| {
            r.made = self.made_roles.is_none() && !self.above[x];
            r.full_span = !self.zones.is_empty() && self.quiet[x];
            if small && !self.quiet[x] {
                let mut scan = TerminologyScan { limits, steps: 0 };
                'zones: for (z, zone) in self.zones.iter().enumerate() {
                    scan.step()?;
                    if let Some(few) = zone.needs(x) {
                        r.probe.add(z, few == zone.all_few);
                    }
                    let Some(want) = zone.stated(x) else { continue };
                    for &p in &nodes[x].parents {
                        scan.step()?;
                        if real[p] && zone.stated(p) == Some(want) {
                            continue 'zones;
                        }
                    }
                    r.stated.add(z, want == zone.all_few);
                }
            }
            for (i, &p) in nodes[x].parents.iter().enumerate() {
                if i % 64 == 63 {
                    poll(limits)?;
                }
                if real[p] {
                    r.made &= self.above[p];
                    r.full_span &= !self.quiet[p];
                }
            }
            Ok(())
        })?;
        self.real = real;
        self.recipes = recipes;
        held.bytes = 0;
        Ok(true)
    }

    /// The node of a class in the lower bound's taxonomy, as [`Taxonomy::node_of`]
    /// gives it.
    fn node_of(&self, k: &Class) -> Option<usize> {
        match &self.names {
            Some(names) => names.node_of(self.tax, k),
            None => self.tax.node_of(k),
        }
    }

    /// A result name T in C ⊑ T or ∃R.T ⊑ U never supplies a witness.
    /// Mark its root through a probe. Putting a guard directly on T can
    /// force a second, conflicting choice on elements that already satisfy
    /// a union. Neither children nor individuals may inherit marks from T.
    pub(super) fn isolate_results(
        &mut self,
        held: &[&K],
        triggers: &[&K],
        top: usize,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        s.reserve(&mut self.passive, self.tax.nodes().len())?;
        for (i, node) in self.tax.nodes().iter().enumerate() {
            if !s.spend_with_poll_interval(1, 32)? {
                return Ok(false);
            }
            self.passive.push(
                i != top
                    && i != self.bottom
                    && node.classes.len() == 1
                    && !guarded::ours(node.classes[0].as_str()),
            );
        }
        for &ax in held.iter().chain(triggers) {
            if !s.spend_with_poll_interval(1, 32)? {
                return Ok(false);
            }
            let names = self.names.as_ref();
            let tax = self.tax;
            let passive = &mut self.passive;
            let mut active = |a: &Class| {
                let node = match names {
                    Some(names) => names.node_of(tax, a),
                    None => tax.node_of(a),
                };
                if let Some(i) = node {
                    passive[i] = false;
                }
            };
            match ax {
                K::Declaration(_) => {}
                K::SubClassOf(C::Class(a), C::Class(_)) => active(a),
                K::SubClassOf(C::ObjectSomeValuesFrom(_, f), C::Class(_))
                    if matches!(f.as_ref(), C::Class(_)) => {}
                _ => {
                    let result = visit_axiom_entities(ax, &mut |e| {
                        if !s.spend_with_poll_interval(1, 32).map_err(Some)? {
                            return Err(None);
                        }
                        if let EntityRef::Class(a) = e {
                            active(a);
                        }
                        Ok(())
                    });
                    match result {
                        Err(Some(e)) => return Err(e),
                        Err(None) => return Ok(false),
                        Ok(()) => {}
                    }
                }
            }
        }
        Ok(true)
    }

    fn passive(&self, x: usize) -> bool {
        self.passive.get(x).copied().unwrap_or(false)
    }

    /// The node of a class that the lower bound leaves satisfiable.
    fn node(&self, k: &Class) -> Option<usize> {
        self.node_of(k).filter(|&n| n != self.bottom)
    }

    /// The classes that give an element the guard that `of` names for each guarded
    /// inclusion, `true` for one successor at most: a span for the inclusions whose
    /// default guard it takes, and the guard itself of any other.
    fn guards(&self, of: &dyn Fn(&Zone) -> Option<bool>, out: &mut Vec<C>) {
        self.guards_indexed(&|_, zone| of(zone), out);
    }

    fn guards_indexed(&self, of: &dyn Fn(usize, &Zone) -> Option<bool>, out: &mut Vec<C>) {
        let mut wants = vec![false; self.zones.len()];
        for (c, zone) in self.zones.iter().enumerate() {
            match of(c, zone) {
                Some(few) if few == zone.all_few => wants[c] = true,
                Some(few) => out.push(guard(c, few)),
                None => {}
            }
        }
        spans(0, wants.len(), &wants, out);
    }

    /// The marks that the classes of a node take on a probe: every mark that the lower
    /// bound does not make needless.
    fn marks(&self, x: usize, out: &mut Vec<C>) {
        if self.above[x] {
            out.push(made());
        }
        if !self.quiet[x] {
            if let Some(recipe) = self.recipes.get(x)
                && self.zones.len() <= Guards::WIDTH
            {
                recipe.probe.emit(&self.zones, out);
            } else {
                self.guards(&|zone| zone.needs(x), out);
            }
        }
    }

    /// Every mark, for an element of no known class.
    fn all(&self) -> Vec<C> {
        if self.made_roles.is_some() {
            if self.zones.is_empty() {
                Vec::new()
            } else {
                vec![span(0, self.zones.len())]
            }
        } else if self.zones.is_empty() {
            vec![made()]
        } else {
            vec![all_marks()]
        }
    }
}

/// A walk of the class expressions of an axiom with their polarities.
struct Walk<'a> {
    /// Holds expansions beyond the input copy through transfer to the output.
    admit_extra: &'a mut dyn FnMut(usize) -> Option<()>,
    slots: &'a Slots,
    plain: Option<&'a Plain<'a>>,
    root_alt: Option<&'a RootAlt>,
    /// named holder node when walking top-level positive conjuncts of `holder ⊑ rhs`
    holder: Option<usize>,
    /// the nodes that the walk of one axiom may still visit
    left: usize,
    changed: bool,
}

impl Walk<'_> {
    fn each(
        &mut self,
        cs: &BTreeSet<C>,
        pos: bool,
        f: fn(&mut Self, &C, bool) -> Option<C>,
    ) -> Option<BTreeSet<C>> {
        cs.iter().map(|c| f(self, c, pos)).collect()
    }

    fn boxed(
        &mut self,
        c: &Option<Box<C>>,
        pos: bool,
        f: fn(&mut Self, &C, bool) -> Option<C>,
    ) -> Option<Option<Box<C>>> {
        match c {
            None => Some(None),
            Some(c) => Some(Some(Box::new(f(self, c, pos)?))),
        }
    }

    /// `≤n R.F` of slot `a` as one at-most restriction of one for each part.
    fn parts(&mut self, a: usize, n: u32, p: &ObjectPropertyExpression) -> Option<C> {
        // The input hold covers one restriction. An exact restriction keeps
        // that copy for the minimum. Each part adds a property, a filler and
        // its part name in a boxed intersection. The outer intersections
        // can overlap while the exact restriction is flattened.
        let count = n as usize;
        let filler = self.slots.list[a].filler.as_str().len();
        let per_part = p
            .named()
            .as_str()
            .len()
            .saturating_add(filler)
            .saturating_add(size_of::<C>())
            .saturating_add(dl_reduce::btree_set_bytes::<C>(2))
            .saturating_add(4 * (guarded::OURS.len() + 2 * usize::BITS as usize));
        let bytes = count
            .saturating_mul(per_part)
            .saturating_add(filler)
            .saturating_add(dl_reduce::btree_set_bytes::<C>(count))
            .saturating_add(dl_reduce::btree_set_bytes::<C>(count + 1));
        (self.admit_extra)(bytes)?;
        self.changed = true;
        let f = self.slots.filler(a);
        Some(and((1..=n).map(|k| {
            C::ObjectMaxCardinality(1, p.clone(), Some(Box::new(and([f.clone(), part(a, k)]))))
        })))
    }

    /// The expression with each at-most restriction of a slot in a positive position
    /// split into the slot's parts. `None` past the bound on nodes.
    fn split(&mut self, e: &C, pos: bool) -> Option<C> {
        self.left = self.left.checked_sub(1)?;
        Some(match e {
            C::ObjectIntersectionOf(cs) => {
                C::ObjectIntersectionOf(self.each(cs, pos, Self::split)?)
            }
            C::ObjectUnionOf(cs) => C::ObjectUnionOf(self.each(cs, pos, Self::split)?),
            C::ObjectComplementOf(c) => C::ObjectComplementOf(Box::new(self.split(c, !pos)?)),
            C::ObjectSomeValuesFrom(p, f) => {
                C::ObjectSomeValuesFrom(p.clone(), Box::new(self.split(f, pos)?))
            }
            C::ObjectAllValuesFrom(p, f) => {
                C::ObjectAllValuesFrom(p.clone(), Box::new(self.split(f, pos)?))
            }
            C::ObjectMinCardinality(n, p, f) => {
                C::ObjectMinCardinality(*n, p.clone(), self.boxed(f, pos, Self::split)?)
            }
            C::ObjectMaxCardinality(n, p, f) => match self.slots.of(p, f) {
                Some((a, parts)) if pos && *n >= 2 => self.parts(a, parts, p)?,
                _ => C::ObjectMaxCardinality(*n, p.clone(), self.boxed(f, !pos, Self::split)?),
            },
            C::ObjectExactCardinality(n, p, f) => match self.slots.of(p, f) {
                Some((a, parts)) if pos && *n >= 2 => and([
                    C::ObjectMinCardinality(*n, p.clone(), f.clone()),
                    self.parts(a, parts, p)?,
                ]),
                _ => e.clone(),
            },
            other => other.clone(),
        })
    }

    /// A filler of a restriction that makes an element, with the marks that no axiom
    /// gives it: the probe of a class that has one, and else the filler beside them.
    fn made(&mut self, f: C) -> C {
        let Some(plain) = self.plain else { return f };
        if plain.made_roles.is_some() && plain.zones.is_empty() {
            return f;
        }
        let marks = match &f {
            C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING => return f,
            C::Class(k) if k.as_str() == crate::vocab::OWL_THING => {
                self.changed = true;
                return probe(k);
            }
            C::Class(k) if !guarded::ours(k.as_str()) => match plain.node_of(k) {
                // a class that the lower bound proved empty makes no element
                Some(x) if x == plain.bottom => return f,
                Some(x) if self.root_alt.is_some_and(|ra| ra.open_ancestors[x]) => {
                    self.changed = true;
                    return fill_probe(k);
                }
                Some(x) if plain.probed[x] => {
                    self.changed = true;
                    return probe(k);
                }
                Some(_) => return f,
                None => plain.all(),
            },
            C::ObjectIntersectionOf(cs) => {
                let mut nodes = Vec::new();
                for c in cs {
                    if let C::Class(k) = c
                        && !guarded::ours(k.as_str())
                        && let Some(x) = plain.node_of(k)
                    {
                        if x == plain.bottom {
                            return f;
                        }
                        nodes.push(x);
                    }
                }
                // a conjunct that takes every mark by an axiom is enough
                if nodes.iter().any(|&x| {
                    !plain.probed[x] && !self.root_alt.is_some_and(|ra| ra.open_ancestors[x])
                }) {
                    return f;
                }
                if nodes.is_empty() {
                    plain.all()
                } else {
                    let mut marks = Vec::new();
                    if nodes.iter().all(|&x| plain.above[x]) {
                        marks.push(made());
                    }
                    // a conjunct below a head or below a guard by an axiom is enough
                    let ra = self.root_alt;
                    plain.guards_indexed(
                        &|z, zone| {
                            let covered = nodes.iter().any(|&x| {
                                zone.below(x)
                                    || (zone.stated(x).is_some()
                                        && !ra
                                            .is_some_and(|r| r.open_ancestors[x] && r.alt_zones[z]))
                            });
                            if covered {
                                return None;
                            }
                            Some(nodes.iter().any(|&x| zone.few(x)))
                        },
                        &mut marks,
                    );
                    marks
                }
            }
            _ => plain.all(),
        };
        if marks.is_empty() {
            return f;
        }
        self.changed = true;
        if let C::ObjectIntersectionOf(cs) = f {
            and(cs.into_iter().chain(marks))
        } else {
            and(std::iter::once(f).chain(marks))
        }
    }

    /// Applies [`Self::made`] and, under role-scoped `made_roles`, attaches `made()` when
    /// `p` can produce an edge of a counted slot property.
    fn made_for(&mut self, p: &ObjectPropertyExpression, f: C) -> C {
        let is_bottom = matches!(&f, C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING);
        let needs_role_made = !is_bottom
            && self
                .plain
                .and_then(|pl| pl.made_roles.as_ref())
                .is_some_and(|mr| mr.contains(p));
        let f = self.made(f);
        if !needs_role_made {
            return f;
        }
        self.changed = true;
        if let C::ObjectIntersectionOf(cs) = f {
            and(cs.into_iter().chain(std::iter::once(made())))
        } else {
            and([f, made()])
        }
    }

    /// The witness of part `k` of slot `a` for an at-least restriction over `p`, using
    /// `filler` (which is below `slot.filler`).
    fn witness_filler(&self, a: usize, k: u32, p: &ObjectPropertyExpression, filler: &Class) -> C {
        let mut cs = vec![
            C::Class(filler.clone()),
            part(a, k),
            if k == 1 { made() } else { rest(a) },
        ];
        if let Some(plain) = self.plain {
            let ra = self.root_alt;
            match plain.node(filler) {
                Some(x) if plain.quiet[x] && !ra.is_some_and(|r| r.open_ancestors[x]) => {}
                Some(x) => plain.guards_indexed(
                    &|z, zone| {
                        let covered = zone.below(x)
                            || (zone.stated(x).is_some()
                                && !ra.is_some_and(|r| r.open_ancestors[x] && r.alt_zones[z]));
                        (!covered).then(|| zone.few(x))
                    },
                    &mut cs,
                ),
                None if !plain.zones.is_empty() => cs.push(span(0, plain.zones.len())),
                None => {}
            }
        }
        C::ObjectSomeValuesFrom(p.clone(), Box::new(and(cs)))
    }

    /// The witness of part `k` of slot `a` for an at-least restriction over `p`.
    fn witness(&self, a: usize, k: u32, p: &ObjectPropertyExpression) -> C {
        self.witness_filler(a, k, p, &self.slots.list[a].filler)
    }

    /// Read-only pre-check of whether [`Self::mark`] would reject (`None`), leave `e`
    /// unchanged (`Some(false)`), or rewrite `e` (`Some(true)`), avoiding clones on
    /// unchanged axioms.
    fn expr_needs_mark(
        e: &C,
        pos: bool,
        slots: &Slots,
        plain: &Plain<'_>,
        root_alt: Option<&RootAlt>,
        holder: Option<usize>,
        left: &mut usize,
    ) -> Option<bool> {
        *left = left.checked_sub(1)?;
        match e {
            C::Class(_) => Some(false),
            C::ObjectIntersectionOf(cs) => {
                let mut any = false;
                for c in cs {
                    any |= Self::expr_needs_mark(c, pos, slots, plain, root_alt, holder, left)?;
                }
                Some(any)
            }
            C::ObjectUnionOf(cs) => {
                let mut any = false;
                for c in cs {
                    any |= Self::expr_needs_mark(c, pos, slots, plain, root_alt, None, left)?;
                }
                Some(any)
            }
            C::ObjectComplementOf(c) => {
                Self::expr_needs_mark(c, !pos, slots, plain, root_alt, None, left)
            }
            C::ObjectSomeValuesFrom(p, f) => {
                if pos
                    && let (Some(h), C::Class(fc)) = (holder, f.as_ref())
                    && let Some(fn_id) = plain.node(fc)
                    && plain
                        .extra_parts
                        .get(p)
                        .is_some_and(|map| map.contains_key(&(h, fn_id)))
                {
                    return Some(true);
                }
                let inner = Self::expr_needs_mark(f, pos, slots, plain, root_alt, None, left)?;
                if !pos || inner {
                    return Some(inner);
                }
                if let Some(mr) = &plain.made_roles {
                    if mr.contains(p)
                        && !matches!(f.as_ref(), C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING)
                    {
                        return Some(true);
                    }
                    if plain.zones.is_empty() {
                        return Some(false);
                    }
                }
                Some(Self::filler_needs_made(f, plain, root_alt))
            }
            C::ObjectAllValuesFrom(_, f) => {
                if !pos {
                    return None;
                }
                Self::expr_needs_mark(f, pos, slots, plain, root_alt, None, left)
            }
            C::ObjectMinCardinality(n, p, f) if pos && *n >= 1 => {
                if let Some((_, parts)) = slots.of(p, f)
                    && (2..=parts).contains(n)
                {
                    return Some(true);
                }
                let role_made = plain.made_roles.as_ref().is_some_and(|mr| mr.contains(p));
                match f {
                    Some(f) => {
                        let inner =
                            Self::expr_needs_mark(f, pos, slots, plain, root_alt, None, left)?;
                        if role_made
                            && !matches!(f.as_ref(), C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING)
                        {
                            return Some(true);
                        }
                        if plain.made_roles.is_some() && plain.zones.is_empty() {
                            return Some(inner);
                        }
                        Some(inner || Self::filler_needs_made(f, plain, root_alt))
                    }
                    None => {
                        Some(role_made || plain.made_roles.is_none() || !plain.zones.is_empty())
                    }
                }
            }
            C::ObjectMinCardinality(_, _, Some(f)) => {
                Self::expr_needs_mark(f, pos, slots, plain, root_alt, None, left)
            }
            C::ObjectMaxCardinality(_, _, Some(f)) => {
                if !pos {
                    return None;
                }
                Self::expr_needs_mark(f, false, slots, plain, root_alt, None, left)
            }
            C::ObjectMaxCardinality(_, _, None) => {
                if !pos {
                    return None;
                }
                Some(false)
            }
            C::ObjectExactCardinality(..) => {
                if !pos {
                    return None;
                }
                Some(true)
            }
            _ => Some(false),
        }
    }

    fn filler_needs_made(f: &C, plain: &Plain<'_>, root_alt: Option<&RootAlt>) -> bool {
        match f {
            C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING => false,
            C::Class(k) if k.as_str() == crate::vocab::OWL_THING => true,
            C::Class(k) if !guarded::ours(k.as_str()) => match plain.node_of(k) {
                Some(x) if x == plain.bottom => false,
                Some(x) => plain.probed[x] || root_alt.is_some_and(|ra| ra.open_ancestors[x]),
                None => true,
            },
            C::Class(_) => true,
            C::ObjectIntersectionOf(_) => true,
            _ => true,
        }
    }

    /// Besides the input copy, a creation site can build a probe from the
    /// filler IRI, or combine the filler with at most one guard per zone.
    /// Allow both intersection trees while flattening, the guard selection
    /// and operand vectors, and one role-scoped mark.
    fn admit_marks(&mut self, filler: Option<&C>) -> Option<()> {
        let (arity, guards, name) = match filler {
            Some(C::ObjectIntersectionOf(cs)) => (cs.len(), self.plain?.zones.len(), 0),
            Some(C::Class(k)) => (1, 1, k.as_str().len()),
            _ => (1, 1, 0),
        };
        let n = guards.checked_add(2)?;
        let count = arity.checked_add(n)?;
        let bytes = dl_reduce::btree_set_bytes::<C>(count)
            .checked_mul(2)?
            .checked_add(count.checked_mul(4 * size_of::<C>())?)?
            .checked_add(n.checked_mul(MARK_BYTES)?)?
            .checked_add(name.checked_mul(4)?)?;
        (self.admit_extra)(bytes)
    }

    fn admit_witnesses(
        &mut self,
        p: &ObjectPropertyExpression,
        filler: &Class,
        count: usize,
    ) -> Option<()> {
        let n = self.plain?.zones.len().checked_add(3)?;
        let per = p
            .named()
            .as_str()
            .len()
            .checked_add(filler.as_str().len())?
            .checked_add(size_of::<C>())?
            .checked_add(dl_reduce::btree_set_bytes::<C>(n))?
            .checked_add(n.checked_mul(MARK_BYTES + 4 * size_of::<C>())?)?;
        (self.admit_extra)(
            count
                .checked_mul(per)?
                .checked_add(dl_reduce::btree_set_bytes::<C>(count))?,
        )
    }

    /// The expression with every restriction that makes an element marked. `None` for
    /// an expression that the bound does not take, one with a universal or an at-most
    /// restriction in a negative position, and past the bound on nodes.
    fn mark(&mut self, e: &C, pos: bool) -> Option<C> {
        self.left = self.left.checked_sub(1)?;
        let saved_holder = self.holder;
        Some(match e {
            C::ObjectIntersectionOf(cs) => {
                C::ObjectIntersectionOf(self.each(cs, pos, Self::mark)?)
            }
            C::ObjectUnionOf(cs) => {
                self.holder = None;
                let res = self.each(cs, pos, Self::mark);
                self.holder = saved_holder;
                C::ObjectUnionOf(res?)
            }
            C::ObjectComplementOf(c) => {
                self.holder = None;
                let res = self.mark(c, !pos);
                self.holder = saved_holder;
                C::ObjectComplementOf(Box::new(res?))
            }
            C::ObjectSomeValuesFrom(p, f) => {
                if pos
                    && let (Some(plain), Some(h), C::Class(fc)) =
                        (self.plain, saved_holder, f.as_ref())
                    && let Some(fn_id) = plain.node(fc)
                    && let Some(&(a, k)) = plain
                        .extra_parts
                        .get(p)
                        .and_then(|map| map.get(&(h, fn_id)))
                {
                    self.changed = true;
                    self.admit_witnesses(p, fc, 1)?;
                    return Some(self.witness_filler(a, k, p, fc));
                }
                self.holder = None;
                let f = self.mark(f, pos);
                self.holder = saved_holder;
                let f = f?;
                let f = if pos {
                    self.admit_marks(Some(&f))?;
                    self.made_for(p, f)
                } else {
                    f
                };
                C::ObjectSomeValuesFrom(p.clone(), Box::new(f))
            }
            C::ObjectAllValuesFrom(p, f) => {
                if !pos {
                    return None;
                }
                self.holder = None;
                let f = self.mark(f, pos);
                self.holder = saved_holder;
                C::ObjectAllValuesFrom(p.clone(), Box::new(f?))
            }
            C::ObjectMinCardinality(n, p, f) if pos && *n >= 1 => match self.slots.of(p, f) {
                Some((a, parts)) if (2..=parts).contains(n) => {
                    self.changed = true;
                    self.admit_witnesses(p, &self.slots.list[a].filler, *n as usize)?;
                    and((1..=*n).map(|k| self.witness(a, k, p)))
                }
                _ => {
                    self.holder = None;
                    self.admit_marks(f.as_deref())?;
                    let f = match f {
                        Some(f) => self.mark(f, pos),
                        None => Some(thing()),
                    };
                    self.holder = saved_holder;
                    C::ObjectMinCardinality(*n, p.clone(), Some(Box::new(self.made_for(p, f?))))
                }
            },
            C::ObjectMinCardinality(n, p, f) => {
                self.holder = None;
                let f = self.boxed(f, pos, Self::mark);
                self.holder = saved_holder;
                C::ObjectMinCardinality(*n, p.clone(), f?)
            }
            C::ObjectMaxCardinality(n, p, f) => {
                if !pos {
                    return None;
                }
                self.holder = None;
                let f = self.boxed(f, false, Self::mark);
                self.holder = saved_holder;
                C::ObjectMaxCardinality(*n, p.clone(), f?)
            }
            C::ObjectExactCardinality(n, p, f) => {
                if !pos {
                    return None;
                }
                self.holder = None;
                // One result, one temporary restriction, and the second
                // result may overlap. The input grant covers the first.
                (self.admit_extra)(
                    dl_reduce::ce_retained_bytes(e)
                        .checked_mul(2)?
                        .checked_add(dl_reduce::btree_set_bytes::<C>(PARTS as usize + 1))?,
                )?;
                let least = self.mark(&C::ObjectMinCardinality(*n, p.clone(), f.clone()), true)?;
                let most = self.mark(&C::ObjectMaxCardinality(*n, p.clone(), f.clone()), true);
                self.holder = saved_holder;
                self.changed = true;
                and([least, most?])
            }
            other => other.clone(),
        })
    }
}

fn disjoint(cs: &Multiset<C>, f: &mut dyn FnMut(&C, bool) -> Option<C>) -> Option<K> {
    let mut all = cs.iter().map(|c| f(c, false)).collect::<Option<Vec<_>>>()?;
    all.sort();
    Some(K::DisjointClasses(Multiset::from_sorted_vec(all)))
}

/// Applies `f` to each class expression of `ax` with its polarity and pushes the axioms
/// that stand for `ax`. `None` for an axiom that `f` does not take.
fn rewritten(ax: &K, f: &mut dyn FnMut(&C, bool) -> Option<C>, out: &mut Vec<K>) -> Option<()> {
    match ax {
        K::SubClassOf(..) | K::EquivalentClasses(_) => {
            for (l, r) in inclusions(ax)? {
                out.push(K::SubClassOf(f(l, false)?, f(r, true)?));
            }
        }
        K::DisjointClasses(cs) => out.push(disjoint(cs, f)?),
        K::DisjointUnion(a, cs) => {
            let a = C::Class(a.clone());
            let union = C::ObjectUnionOf(cs.iter().cloned().collect());
            out.push(K::SubClassOf(a.clone(), f(&union, true)?));
            for c in cs.iter() {
                out.push(K::SubClassOf(f(c, false)?, a.clone()));
            }
            out.push(disjoint(cs, f)?);
        }
        K::ObjectPropertyDomain(p, c) => out.push(K::ObjectPropertyDomain(p.clone(), f(c, true)?)),
        K::ObjectPropertyRange(p, c) => out.push(K::ObjectPropertyRange(p.clone(), f(c, true)?)),
        K::DataPropertyDomain(p, c) => out.push(K::DataPropertyDomain(p.clone(), f(c, true)?)),
        K::ClassAssertion(c, i) => out.push(K::ClassAssertion(f(c, true)?, i.clone())),
        K::HasKey(c, ps, ds) => out.push(K::HasKey(f(c, false)?, ps.clone(), ds.clone())),
        other => out.push(other.clone()),
    }
    Some(())
}

fn keep(out: &mut Vec<K>, k: K, s: &Scratch<'_>) -> Result<(), Error> {
    s.grow(dl_reduce::axiom_retained_heap_bytes(&k))?;
    s.push(out, k)
}

fn below(out: &mut Vec<K>, sub: C, sup: C, s: &Scratch<'_>) -> Result<(), Error> {
    keep(out, K::SubClassOf(sub, sup), s)
}

/// Hold the temporary class and probe names while emitting their axioms.
/// The filler and root probes can coexist. Allow for formatting overlap
/// and the single default mark returned for a passive class.
fn probe_scratch<'m>(iri: &str, filler: bool, s: &Scratch<'m>) -> Result<Held<'m>, Error> {
    let mut tmp = Held::new(s.meter);
    let len = iri.len().saturating_add(guarded::OURS.len() + 3);
    tmp.grow(
        len.saturating_mul(if filler { 5 } else { 3 })
            .saturating_add(MARK_BYTES + size_of::<C>()),
        s,
    )?;
    Ok(tmp)
}

/// All operands are named classes. Admit each clone and the intersection
/// before building them, then transfer only the retained bytes to the round.
fn probe_below(
    out: &mut Vec<K>,
    sub: &C,
    marks: &[C],
    sup: &C,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if !s.spend_with_poll_interval(1, 32)? {
        return Ok(false);
    }
    let mut held = Held::new(s.meter);
    let mut retained =
        dl_reduce::ce_retained_bytes(sub).saturating_add(dl_reduce::ce_retained_bytes(sup));
    held.grow(retained, s)?;
    let lhs = if marks.is_empty() {
        sub.clone()
    } else {
        held.grow(dl_reduce::btree_set_bytes::<C>(marks.len() + 1), s)?;
        let mut cs = BTreeSet::new();
        cs.insert(sub.clone());
        for mark in marks {
            if !s.spend_with_poll_interval(1, 32)? {
                return Ok(false);
            }
            let bytes = dl_reduce::ce_retained_bytes(mark);
            held.grow(bytes, s)?;
            if cs.insert(mark.clone()) {
                retained = retained.saturating_add(bytes);
            }
        }
        retained = retained.saturating_add(dl_reduce::btree_set_bytes::<C>(cs.len()));
        C::ObjectIntersectionOf(cs)
    };
    s.push(out, K::SubClassOf(lhs, sup.clone()))?;
    held.bytes -= retained;
    Ok(true)
}

/// Whether `triggers` has a positive at-most restriction of two or more alongside an
/// exact cardinality or at-least restriction of two or more on the same property, which
/// plain upper bounds (`≤n` → `≤1`) necessarily collapse to unsatisfiability.
pub(super) fn has_counted_pair(triggers: &[&K]) -> bool {
    let mut max_props: Vec<&ObjectPropertyExpression> = Vec::new();
    let mut min_props: Vec<&ObjectPropertyExpression> = Vec::new();
    fn visit<'a>(
        e: &'a C,
        pos: bool,
        left: &mut usize,
        max_props: &mut Vec<&'a ObjectPropertyExpression>,
        min_props: &mut Vec<&'a ObjectPropertyExpression>,
        exact: &mut bool,
    ) {
        let Some(next) = left.checked_sub(1) else {
            return;
        };
        *left = next;
        match e {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    visit(c, pos, left, max_props, min_props, exact);
                }
            }
            C::ObjectComplementOf(c) => visit(c, !pos, left, max_props, min_props, exact),
            C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
                visit(f, pos, left, max_props, min_props, exact);
            }
            C::ObjectExactCardinality(n, _, _) if pos && (2..=PARTS).contains(n) => {
                *exact = true;
            }
            C::ObjectMaxCardinality(n, p, f) => {
                if pos && (2..=PARTS).contains(n) {
                    max_props.push(p);
                }
                if let Some(f) = f {
                    visit(f, !pos, left, max_props, min_props, exact);
                }
            }
            C::ObjectMinCardinality(n, p, f) => {
                if pos && *n >= 2 {
                    min_props.push(p);
                }
                if let Some(f) = f {
                    visit(f, pos, left, max_props, min_props, exact);
                }
            }
            _ => {}
        }
    }
    let mut exact = false;
    for &ax in triggers {
        let mut left = EXPR_NODES;
        match inclusions(ax) {
            Some(read) => {
                for (l, r) in read {
                    visit(
                        l,
                        false,
                        &mut left,
                        &mut max_props,
                        &mut min_props,
                        &mut exact,
                    );
                    visit(
                        r,
                        true,
                        &mut left,
                        &mut max_props,
                        &mut min_props,
                        &mut exact,
                    );
                }
            }
            None => match ax {
                K::ClassAssertion(c, _)
                | K::ObjectPropertyDomain(_, c)
                | K::ObjectPropertyRange(_, c)
                | K::DataPropertyDomain(_, c) => {
                    visit(
                        c,
                        true,
                        &mut left,
                        &mut max_props,
                        &mut min_props,
                        &mut exact,
                    );
                }
                _ => {}
            },
        }
        if exact {
            return true;
        }
    }
    max_props.iter().any(|p| min_props.contains(p))
}

/// Borrow the property, filler and holder together. A rejected axiom
/// contributes no slots and needs no owned copy of any IRI.
struct Candidate<'a> {
    property: &'a ObjectPropertyExpression,
    filler: &'a str,
    holder: Option<&'a Class>,
    parts: u32,
}

struct SlotScan<'a, 'm> {
    found: Vec<Candidate<'a>>,
    temporary: Held<'m>,
    left: usize,
}

impl<'a> SlotScan<'a, '_> {
    fn collect(
        &mut self,
        e: &'a C,
        pos: bool,
        holder: Option<&'a Class>,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        s.scan_step()?;
        if self.left == 0 {
            return Ok(false);
        }
        self.left -= 1;
        match e {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    if !self.collect(c, pos, holder, s)? {
                        return Ok(false);
                    }
                }
            }
            C::ObjectComplementOf(c) => return self.collect(c, !pos, holder, s),
            C::ObjectSomeValuesFrom(_, f)
            | C::ObjectAllValuesFrom(_, f)
            | C::ObjectMinCardinality(_, _, Some(f)) => return self.collect(f, pos, holder, s),
            C::ObjectMaxCardinality(n, p, f) | C::ObjectExactCardinality(n, p, f) => {
                if pos
                    && (2..=PARTS).contains(n)
                    && let Some(filler) = filler_iri(f)
                {
                    self.temporary.push_vec(
                        &mut self.found,
                        Candidate {
                            property: p,
                            filler,
                            holder,
                            parts: *n,
                        },
                        s,
                    )?;
                } else if let C::ObjectMaxCardinality(_, _, Some(f)) = e {
                    return self.collect(f, !pos, holder, s);
                }
            }
            _ => {}
        }
        Ok(true)
    }

    // Visit the same polarities as rewritten without materializing its
    // throwaway axioms, in particular the union of a disjoint union.
    fn read(&mut self, ax: &'a K, s: &Scratch<'_>) -> Result<bool, ScanStop> {
        self.found.clear();
        self.left = EXPR_NODES;
        if let Some(read) = inclusions(ax) {
            for (l, r) in read {
                let holder = match l {
                    C::Class(k) => Some(k),
                    _ => None,
                };
                if !self.collect(r, true, holder, s)? || !self.collect(l, false, None, s)? {
                    return Ok(false);
                }
            }
        } else {
            match ax {
                K::DisjointUnion(_, cs) | K::DisjointClasses(cs) => {
                    if matches!(ax, K::DisjointUnion(..)) {
                        self.left -= 1;
                        let mut prev = None;
                        for c in cs {
                            s.scan_step()?;
                            if prev != Some(c) && !self.collect(c, true, None, s)? {
                                return Ok(false);
                            }
                            prev = Some(c);
                        }
                        for c in cs {
                            if !self.collect(c, false, None, s)? {
                                return Ok(false);
                            }
                        }
                    }
                    for c in cs {
                        if !self.collect(c, false, None, s)? {
                            return Ok(false);
                        }
                    }
                }
                K::ObjectPropertyDomain(_, c)
                | K::ObjectPropertyRange(_, c)
                | K::DataPropertyDomain(_, c)
                | K::ClassAssertion(c, _) => {
                    return self.collect(c, true, None, s);
                }
                K::HasKey(c, ..) => return self.collect(c, false, None, s),
                _ => {}
            }
        }
        Ok(true)
    }
}

/// The slots of the axioms that are not Horn, each with the named classes that an axiom
/// places below one of its restrictions. `None` past the call's bounds.
pub(super) fn slots(triggers: &[&K], s: &Scratch<'_>) -> Result<Option<Slots>, Error> {
    let mark = s.meter.mark();
    let result = ScanStop::finish(collect_slots(triggers, s));
    if !matches!(result, Ok(Some(_))) {
        s.meter.settle(mark, 0, 0);
    }
    result
}

fn collect_slots(triggers: &[&K], s: &Scratch<'_>) -> Result<Slots, ScanStop> {
    let mut out = Slots::default();
    let mut scan = SlotScan {
        found: Vec::new(),
        temporary: Held::new(s.meter),
        left: 0,
    };
    for &ax in triggers {
        s.scan_step()?;
        if !scan.read(ax, s)? {
            continue;
        }
        for Candidate {
            property,
            filler,
            holder,
            parts,
        } in scan.found.drain(..)
        {
            s.scan_step()?;
            let a = match out.position(property, filler) {
                Ok(i) => out.index[i],
                Err(i) => {
                    if out.list.len() >= SLOTS {
                        return Err(ScanStop::Over);
                    }
                    s.grow(
                        filler
                            .len()
                            .checked_add(property.named().as_str().len())
                            .ok_or(ScanStop::Over)?,
                    )?;
                    let a = out.list.len();
                    s.reserve(&mut out.index, 1)?;
                    s.reserve(&mut out.list, 1)?;
                    out.index.insert(i, a);
                    out.list.push(Slot {
                        property: property.clone(),
                        filler: Class::new(filler),
                        parts,
                        holders: Vec::new(),
                        open: false,
                    });
                    a
                }
            };
            let slot = &mut out.list[a];
            slot.parts = slot.parts.min(parts);
            match holder {
                Some(holder) => {
                    s.grow(holder.as_str().len())?;
                    s.reserve(&mut slot.holders, 1)?;
                    slot.holders.push(holder.clone());
                }
                None => slot.open = true,
            }
        }
    }
    Ok(out)
}

/// Whether a guarded inclusion is one in a union.
pub(super) fn covers(heads: &[Head]) -> bool {
    heads.iter().any(|head| head.counted.is_none())
}

/// Maximum connected union group size across all guarded unions in `heads`.
pub(super) fn max_union_group_size(heads: &[Head]) -> usize {
    let mut max_sz = 0usize;
    for head in heads {
        if head.counted.is_none() {
            for &(_, sz) in &head.places {
                max_sz = max_sz.max(sz);
            }
            max_sz = max_sz.max(head.exprs.len());
        }
    }
    max_sz
}

/// Groups guarded union head clause indices into coherent rotation units: clauses sharing
/// a connected `group_id` OR linked by an unresolved lower-bound subsumption `lhs(child) ⊑ lhs(parent)`
/// (where `lhs(child)` is not already below a single disjunct of `parent`) stay together so
/// global rotation and poison bisection never split a child union from its parent union.
pub(super) fn rotation_units<'m>(
    heads: &[Head],
    tax: &Taxonomy,
    rows: &Closure,
    s: &Scratch<'m>,
) -> Result<(Vec<Vec<usize>>, Held<'m>), Error> {
    let mark = s.meter.mark();
    let res = (|| -> Result<Vec<Vec<usize>>, Error> {
        let n = heads.len();
        let bottom = rows.bottom as usize;
        let mut union_clauses: Vec<usize> = Vec::new();
        for (c, head) in heads.iter().enumerate() {
            if c.is_multiple_of(32) {
                poll(s.limits)?;
            }
            if head.counted.is_none() && (!head.classes.is_empty() || !head.exprs.is_empty()) {
                s.push(&mut union_clauses, c)?;
            }
        }
        if union_clauses.is_empty() {
            return Ok(Vec::new());
        }
        let mut parent: Vec<usize> = Vec::new();
        s.reserve(&mut parent, n)?;
        parent.extend(0..n);
        fn find(p: &mut [usize], mut x: usize) -> usize {
            while p[x] != x {
                p[x] = p[p[x]];
                x = p[x];
            }
            x
        }
        let merge = |p: &mut [usize], a: usize, b: usize| {
            let ra = find(p, a);
            let rb = find(p, b);
            if ra != rb {
                if ra < rb {
                    p[rb] = ra;
                } else {
                    p[ra] = rb;
                }
            }
        };
        let mut by_gid: FxHashMap<usize, usize> = FxHashMap::default();
        let mut lhs_node: Vec<Option<u32>> = Vec::new();
        s.reserve(&mut lhs_node, n)?;
        lhs_node.resize(n, None);
        let mut disj_nodes: Vec<Vec<u32>> = Vec::new();
        s.reserve(&mut disj_nodes, n)?;
        disj_nodes.resize_with(n, Vec::new);
        for (idx, &c) in union_clauses.iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            if let Some(&prev) = by_gid.get(&heads[c].group_id) {
                merge(&mut parent, prev, c);
            } else {
                s.hash_map_insert(&mut by_gid, heads[c].group_id, c)?;
            }
            if heads[c].lhs.len() == 1
                && let Some(ln) = tax.node_of(&heads[c].lhs[0])
                && ln != bottom
            {
                lhs_node[c] = Some(ln as u32);
            }
            for k in &heads[c].classes {
                if let Some(x) = tax.node_of(k).filter(|&x| x != bottom) {
                    s.push(&mut disj_nodes[c], x as u32)?;
                }
            }
        }
        // Map each lower-bound node to union clauses whose single LHS is that node.
        let mut by_lhs: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
        for (idx, &c) in union_clauses.iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            if let Some(ln) = lhs_node[c] {
                let entry = s.hash_map_entry(&mut by_lhs, ln)?;
                s.push(entry, c)?;
            }
        }
        let mut steps = 0usize;
        for &c in &union_clauses {
            let Some(cn) = lhs_node[c] else { continue };
            for &anc in rows.above[cn as usize].iter() {
                if steps.is_multiple_of(32) {
                    poll(s.limits)?;
                }
                steps = steps.saturating_add(1);
                if anc == cn {
                    continue;
                }
                let Some(p_clauses) = by_lhs.get(&anc) else {
                    continue;
                };
                for &pc in p_clauses {
                    let already_resolved = disj_nodes[pc]
                        .iter()
                        .any(|&dn| cn == dn || rows.has(cn, dn));
                    if !already_resolved {
                        merge(&mut parent, pc, c);
                    }
                }
            }
        }
        let mut groups: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
        for (idx, &c) in union_clauses.iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            let root = find(&mut parent, c);
            let entry = s.hash_map_entry(&mut groups, root)?;
            s.push(entry, c)?;
        }
        let mut ordered: Vec<(usize, Vec<usize>)> = Vec::new();
        s.reserve(&mut ordered, groups.len())?;
        ordered.extend(groups);
        ordered.sort_unstable_by_key(|(r, _)| *r);
        let mut out: Vec<Vec<usize>> = Vec::new();
        s.reserve(&mut out, ordered.len())?;
        for (_, group) in ordered {
            out.push(group);
        }
        Ok(out)
    })();
    let kept = res.as_ref().map_or(0, |out| {
        vec_bytes(out).saturating_add(out.iter().map(vec_bytes).sum::<usize>())
    });
    s.meter.settle(mark, 0, kept);
    res.map(|out| (out, Held::from_bytes(s.meter, kept)))
}

#[derive(Clone, Copy)]
enum RotChoice<'a> {
    Class(&'a Class),
    Expr(&'a C),
}

impl RotChoice<'_> {
    fn to_expr(self) -> C {
        match self {
            RotChoice::Class(k) => C::Class(k.clone()),
            RotChoice::Expr(e) => e.clone(),
        }
    }
}

/// Returns the subset of `units` indices for which hierarchy-consistent rotation `rot`
/// actually changes at least one union head's choice relative to `pick`.
pub(super) fn changed_rotation_units<'m>(
    heads: &[Head],
    units: &[Vec<usize>],
    pick: usize,
    rot: usize,
    tax: &Taxonomy,
    rows: &Closure,
    s: &Scratch<'m>,
) -> Result<(Vec<usize>, Held<'m>), Error> {
    let mark = s.meter.mark();
    let res = (|| -> Result<Vec<usize>, Error> {
        let spec = RotSpec {
            rot,
            tax,
            rows,
            active: None,
        };
        let (choices, _choices_held) = compute_rot_choices(heads, spec, s)?;
        let mut out = Vec::new();
        for (u_idx, clauses) in units.iter().enumerate() {
            if u_idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            let changed = clauses.iter().any(|&c| {
                let Some(rot_c) = choices.get(c).and_then(|o| *o) else {
                    return false;
                };
                if !heads[c].classes.is_empty() && heads[c].exprs.is_empty() {
                    let def_k = heads[c].chosen(pick, None);
                    !matches!(rot_c, RotChoice::Class(rk) if def_k == Some(rk))
                } else {
                    let def_e = heads[c].chosen_expr(pick, None);
                    !matches!(rot_c, RotChoice::Expr(re) if def_e == Some(re))
                }
            });
            if changed {
                s.push(&mut out, u_idx)?;
            }
        }
        Ok(out)
    })();
    let kept = res.as_ref().map_or(0, vec_bytes);
    s.meter.settle(mark, 0, kept);
    res.map(|out| (out, Held::from_bytes(s.meter, kept)))
}

/// Computes hierarchy-consistent rotated disjunct choices for all guarded union clauses
/// permitted by `spec.active`, processing ancestor unions before descendant unions so
/// hierarchical union families pick mutually compatible disjuncts even when IRI order differs.
fn compute_rot_choices<'a, 'm>(
    heads: &'a [Head],
    spec: RotSpec<'_>,
    s: &Scratch<'m>,
) -> Result<(Vec<Option<RotChoice<'a>>>, Held<'m>), Error> {
    let mark = s.meter.mark();
    let res = (|| -> Result<Vec<Option<RotChoice<'a>>>, Error> {
        let n = heads.len();
        let bottom = spec.rows.bottom as usize;
        let mut out: Vec<Option<RotChoice<'a>>> = Vec::new();
        s.reserve(&mut out, n)?;
        out.resize(n, None);
        let mut order: Vec<(usize, usize, Option<u32>)> = Vec::new();
        for (c, head) in heads.iter().enumerate() {
            if c.is_multiple_of(32) {
                poll(s.limits)?;
            }
            if head.counted.is_some()
                || (head.classes.is_empty() && head.exprs.is_empty())
                || spec
                    .active
                    .is_some_and(|m| !m.get(c).copied().unwrap_or(false))
            {
                continue;
            }
            let ln = if head.lhs.len() == 1 {
                spec.tax
                    .node_of(&head.lhs[0])
                    .filter(|&x| x != bottom)
                    .map(|x| x as u32)
            } else {
                None
            };
            let depth = ln.map_or(usize::MAX, |x| spec.rows.above[x as usize].len());
            s.push(&mut order, (depth, c, ln))?;
        }
        order.sort_unstable();
        let mut chosen_for_lhs: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut constraints: Vec<u32> = Vec::new();
        for (idx, &(_, c, ln)) in order.iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            let head = &heads[c];
            if !head.classes.is_empty() && head.exprs.is_empty() {
                let mut chosen_cls: Option<&Class> = None;
                if let Some(cn) = ln {
                    constraints.clear();
                    for &anc in spec.rows.above[cn as usize].iter() {
                        if anc == cn {
                            continue;
                        }
                        if let Some(anc_ds) = chosen_for_lhs.get(&anc) {
                            for &ad in anc_ds {
                                let mut hit = false;
                                let mut miss = false;
                                for k in &head.classes {
                                    if let Some(dn) = spec.tax.node_of(k).filter(|&x| x != bottom) {
                                        let dn = dn as u32;
                                        if dn == ad || spec.rows.has(dn, ad) {
                                            hit = true;
                                        } else {
                                            miss = true;
                                        }
                                    }
                                }
                                if hit && miss {
                                    s.push(&mut constraints, ad)?;
                                }
                            }
                        }
                    }
                    if !constraints.is_empty() {
                        let mut best_score = 0usize;
                        let mut best_idx: Option<usize> = None;
                        let mut best_rot_key = usize::MAX;
                        for (i, k) in head.classes.iter().enumerate() {
                            let score =
                                spec.tax
                                    .node_of(k)
                                    .filter(|&x| x != bottom)
                                    .map_or(0, |dn| {
                                        let dn = dn as u32;
                                        constraints
                                            .iter()
                                            .filter(|&&ad| dn == ad || spec.rows.has(dn, ad))
                                            .count()
                                    });
                            let (place, size) = head
                                .places
                                .get(i)
                                .copied()
                                .unwrap_or((i, head.classes.len()));
                            let size = size.max(1);
                            let rot_key = (place + size - (spec.rot % size)) % size;
                            if score > best_score || (score == best_score && rot_key < best_rot_key)
                            {
                                best_score = score;
                                best_rot_key = rot_key;
                                best_idx = Some(i);
                            }
                        }
                        if best_score > 0
                            && let Some(i) = best_idx
                        {
                            chosen_cls = head.classes.get(i);
                        }
                    }
                }
                let chosen_cls = chosen_cls.or_else(|| head.chosen_rot(spec.rot));
                if let Some(k) = chosen_cls {
                    if let Some(cn) = ln
                        && let Some(dn) = spec.tax.node_of(k).filter(|&x| x != bottom)
                    {
                        let entry = s.hash_map_entry(&mut chosen_for_lhs, cn)?;
                        s.push(entry, dn as u32)?;
                    }
                    out[c] = Some(RotChoice::Class(k));
                }
            } else if !head.exprs.is_empty() {
                out[c] = head.chosen_expr_rot(spec.rot).map(RotChoice::Expr);
            }
        }
        Ok(out)
    })();
    let kept = res.as_ref().map_or(0, vec_bytes);
    s.meter.settle(mark, 0, kept);
    res.map(|out| (out, Held::from_bytes(s.meter, kept)))
}

/// Lower-bound node IDs of classes that appear directly as a disjunct of a guarded union.
pub(super) fn union_disjunct_nodes(
    heads: &[Head],
    tax: &Taxonomy,
    bottom: usize,
) -> FxHashSet<u32> {
    let mut out = FxHashSet::default();
    for head in heads {
        if head.counted.is_none() {
            for class in &head.classes {
                if let Some(n) = tax.node_of(class)
                    && n != bottom
                {
                    out.insert(n as u32);
                }
            }
        }
    }
    out
}

/// Filters `candidates` to lower-bound nodes that differentiate at least one guarded union
/// (some disjunct is at or below the node in `rows` while another disjunct is not), so
/// shunning them can flip 3+ way unions even when individual disjuncts cancelled out and
/// only a shared superclass remains in `cap.extras`.
pub(super) fn differentiating_shun_nodes(
    heads: &[Head],
    tax: &Taxonomy,
    rows: &Closure,
    candidates: &[u32],
) -> Vec<u32> {
    let bottom = rows.bottom as usize;
    let union_lists: Vec<Vec<u32>> = heads
        .iter()
        .filter(|h| h.counted.is_none() && h.classes.len() >= 2)
        .map(|h| {
            h.classes
                .iter()
                .filter_map(|c| tax.node_of(c).filter(|&n| n != bottom).map(|n| n as u32))
                .collect()
        })
        .filter(|v: &Vec<u32>| v.len() >= 2)
        .collect();
    candidates
        .iter()
        .copied()
        .filter(|&l| {
            union_lists.iter().any(|ds| {
                let mut hit = false;
                let mut miss = false;
                for &d in ds {
                    if d == l || rows.has(d, l) {
                        hit = true;
                    } else {
                        miss = true;
                    }
                    if hit && miss {
                        return true;
                    }
                }
                false
            })
        })
        .collect()
}

enum DomainRangeUnion<'a> {
    ObjDomain(&'a ObjectPropertyExpression, &'a C),
    ObjRange(&'a ObjectPropertyExpression, &'a C),
    DataDomain(&'a DataProperty, &'a C),
}

impl<'a> DomainRangeUnion<'a> {
    fn range(&self) -> &'a C {
        match self {
            DomainRangeUnion::ObjDomain(_, r)
            | DomainRangeUnion::ObjRange(_, r)
            | DomainRangeUnion::DataDomain(_, r) => r,
        }
    }
}

/// The domain/range restriction rewritten as its proxy axiom when `r` is a guardable union.
fn domain_range_union(
    ax: &K,
    allow_cover: bool,
    allow_mixed: bool,
) -> Option<DomainRangeUnion<'_>> {
    let ok =
        |r: &C| (allow_cover && cover(r).is_some()) || (allow_mixed && mixed_cover(r).is_some());
    match ax {
        K::ObjectPropertyDomain(p, r) if ok(r) => Some(DomainRangeUnion::ObjDomain(p, r)),
        K::ObjectPropertyRange(p, r) if ok(r) => Some(DomainRangeUnion::ObjRange(p, r)),
        K::DataPropertyDomain(p, r) if ok(r) => Some(DomainRangeUnion::DataDomain(p, r)),
        _ => None,
    }
}

/// Give a binary named disjoint union the same guards as a stated cover.
/// Keep its two reverse inclusions and the disjointness in the upper bound.
pub(super) fn guarded_unions<'a, 'm>(
    triggers: &[&'a K],
    owned: &'a mut MeteredAxioms<'m>,
    s: &Scratch<'m>,
) -> Result<Option<Vec<&'a K>>, Error> {
    let mut out = Vec::new();
    for &ax in triggers {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let K::DisjointUnion(k, members) = ax
            && let [C::Class(a), C::Class(b)] = members.as_slice()
            && a != b
        {
            if !s.spend(12)? {
                return Ok(None);
            }
            let mut tmp = Held::new(s.meter);
            tmp.grow(
                dl_reduce::btree_set_bytes::<C>(2)
                    .saturating_add(2 * size_of::<C>())
                    .saturating_add(
                        3usize.saturating_mul(
                            k.as_str()
                                .len()
                                .saturating_add(a.as_str().len())
                                .saturating_add(b.as_str().len()),
                        ),
                    ),
                s,
            )?;
            let mut union = BTreeSet::new();
            for member in members.iter() {
                union.insert(member.clone());
                owned.push(K::SubClassOf(member.clone(), C::Class(k.clone())), s)?;
            }
            owned.push(
                K::SubClassOf(C::Class(k.clone()), C::ObjectUnionOf(union)),
                s,
            )?;
            owned.push(K::DisjointClasses(members.clone()), s)?;
        } else {
            s.push(&mut out, ax)?;
        }
    }
    for k in owned.as_slice() {
        if !s.spend(1)? {
            return Ok(None);
        }
        s.push(&mut out, k)?;
    }
    Ok(Some(out))
}

/// In a binary property cover, prefer the second member when the first is a
/// filler of a disjoint existential and the second is not. This only ranks
/// alternatives. A clash is never inferred here. The two masks rotate the
/// affected property heads forward and hold other property heads at the
/// first choice while the class heads visit opposite orders.
pub(super) fn property_masks(
    held: &[&K],
    heads: &[Head],
    s: &Scratch<'_>,
) -> Result<Option<[Vec<bool>; 2]>, Error> {
    let mut risk = FxHashSet::default();
    for &ax in held {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let K::DisjointClasses(cs) = ax
            && let [
                C::ObjectSomeValuesFrom(_, left),
                C::ObjectSomeValuesFrom(_, right),
            ] = cs.as_slice()
            && let (C::Class(a), C::Class(b)) = (left.as_ref(), right.as_ref())
        {
            if !s.spend(2)? {
                return Ok(None);
            }
            s.hash_set_insert(&mut risk, a)?;
            s.hash_set_insert(&mut risk, b)?;
        }
    }
    let mut forward = Vec::new();
    let mut reverse = Vec::new();
    s.reserve(&mut forward, heads.len())?;
    s.reserve(&mut reverse, heads.len())?;
    for head in heads {
        if !s.spend(1 + head.places.len())? {
            return Ok(None);
        }
        let role = head.group_id & 1 == 1 && head.counted.is_none();
        // Each proposed pick can scan the role alternatives once for the
        // default and once for a distinct root choice. Prepay both scans.
        let arity = head.places.len().saturating_add(head.exprs.len());
        if role && !s.spend(arity.saturating_mul(2 * UPPERS))? {
            return Ok(None);
        }
        let flip = role
            && head.exprs.is_empty()
            && head.group_size() == 2
            && matches!(head.classes.as_slice(), [a, b] if risk.contains(a) && !risk.contains(b));
        forward.push(flip);
        reverse.push(role && !flip);
    }
    Ok(Some([forward, reverse]))
}

#[cfg(test)]
#[test]
fn split_masks_distinguish_property_and_class_covers() {
    let p = ObjectPropertyExpression::Property(ObjectProperty::new("urn:test:p"));
    let a = C::Class(Class::new("urn:test:A"));
    let b = C::Class(Class::new("urn:test:B"));
    let e = C::Class(Class::new("urn:test:E"));
    let h = C::Class(Class::new("urn:test:H"));
    let u = C::ObjectUnionOf([a.clone(), b.clone()].into());
    let other = C::ObjectUnionOf([e.clone(), h.clone()].into());
    let domain = K::ObjectPropertyDomain(p.clone(), u.clone());
    let range = K::ObjectPropertyRange(p.clone(), u.clone());
    let inclusion = K::SubClassOf(h, u);
    let unrelated = K::ObjectPropertyDomain(p.clone(), other);
    let causes = Multiset::from_sorted_vec(vec![
        C::ObjectSomeValuesFrom(p.clone(), Box::new(a)),
        C::ObjectSomeValuesFrom(p, Box::new(C::Class(Class::new("urn:test:Z")))),
    ]);
    let conflict = K::DisjointClasses(causes);
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let heads = heads(&[&domain, &range, &inclusion, &unrelated], true, true, &s)
        .unwrap()
        .unwrap();
    let [forward, reverse] = property_masks(&[&conflict], &heads, &s).unwrap().unwrap();
    assert_eq!(forward, [true, true, false, false]);
    assert_eq!(reverse, [false, false, false, true]);
    s.work.set(ROW_WORK);
    assert!(property_masks(&[&conflict], &heads, &s).unwrap().is_none());
}
/// The guarded inclusions among the axioms that are not Horn, in the order that
/// [`parted`] meets them. `None` past the call's bound on rows.
pub(super) fn heads(
    triggers: &[&K],
    guard_enums: bool,
    allow_dr_unions: bool,
    s: &Scratch<'_>,
) -> Result<Option<Vec<Head>>, Error> {
    let mark = s.meter.mark();
    let result = collect_heads(triggers, guard_enums, allow_dr_unions, s);
    if !matches!(result, Ok(Some(_))) {
        s.meter.settle(mark, 0, 0);
    }
    result
}

fn collect_heads(
    triggers: &[&K],
    guard_enums: bool,
    allow_dr_unions: bool,
    s: &Scratch<'_>,
) -> Result<Option<Vec<Head>>, Error> {
    let mut out = Vec::new();
    for &ax in triggers {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let Some(dru) = domain_range_union(ax, allow_dr_unions, guard_enums) {
            if out.len() >= GUARDED {
                continue;
            }
            let r = dru.range();
            let head = if let Some(classes) = cover(r) {
                Head {
                    classes: cover_classes(classes, s)?,
                    exprs: Vec::new(),
                    members: Vec::new(),
                    lhs: Vec::new(),
                    counted: None,
                    more: true,
                    few: false,
                    places: Vec::new(),
                    group_id: 1,
                }
            } else if let Some(exprs) = mixed_cover(r) {
                let classes = exprs
                    .iter()
                    .filter_map(|e| match e {
                        C::Class(k) => Some(k.clone()),
                        _ => None,
                    })
                    .collect();
                Head {
                    classes,
                    exprs,
                    members: Vec::new(),
                    lhs: Vec::new(),
                    counted: None,
                    more: true,
                    few: false,
                    places: Vec::new(),
                    group_id: 1,
                }
            } else {
                continue;
            };
            if !head.exprs.is_empty() {
                s.grow(
                    head.classes
                        .iter()
                        .map(|k| k.as_str().len() + size_of::<Class>())
                        .sum(),
                )?;
            }
            s.push(&mut out, head)?;
            continue;
        }
        let Some(read) = inclusions(ax) else { continue };
        for (l, r) in read {
            if out.len() >= GUARDED {
                break;
            }
            let head = if let Some(count) = counted(l, r) {
                let filler_bytes = match count.filler.as_deref() {
                    None => crate::vocab::OWL_THING.len(),
                    Some(C::Class(k)) => k.as_str().len(),
                    _ => 0,
                };
                s.grow(
                    size_of::<Class>()
                        .saturating_add(count.head.as_str().len())
                        .saturating_add(count.property.named().as_str().len())
                        .saturating_add(filler_bytes),
                )?;
                Head {
                    classes: vec![count.head.clone()],
                    exprs: Vec::new(),
                    members: Vec::new(),
                    lhs: named_conjuncts(l, s)?,
                    counted: Some((count.property.clone(), named(count.filler))),
                    more: count.more().is_some(),
                    few: count.few(),
                    places: Vec::new(),
                    group_id: 0,
                }
            } else if let Some(classes) = cover(r) {
                Head {
                    classes: cover_classes(classes, s)?,
                    exprs: Vec::new(),
                    members: Vec::new(),
                    lhs: named_conjuncts(l, s)?,
                    counted: None,
                    more: true,
                    few: false,
                    places: Vec::new(),
                    group_id: 0,
                }
            } else if guard_enums && let Some(exprs) = mixed_cover(r) {
                let classes = exprs
                    .iter()
                    .filter_map(|e| match e {
                        C::Class(k) => Some(k.clone()),
                        _ => None,
                    })
                    .collect();
                Head {
                    classes,
                    exprs,
                    members: Vec::new(),
                    lhs: named_conjuncts(l, s)?,
                    counted: None,
                    more: true,
                    few: false,
                    places: Vec::new(),
                    group_id: 0,
                }
            } else if guard_enums && let Some(members) = enum_cover(r) {
                Head {
                    classes: Vec::new(),
                    exprs: Vec::new(),
                    members: members.into_iter().cloned().collect(),
                    lhs: named_conjuncts(l, s)?,
                    counted: None,
                    more: true,
                    few: false,
                    places: Vec::new(),
                    group_id: 0,
                }
            } else {
                continue;
            };
            if !head.exprs.is_empty() {
                s.grow(
                    head.classes
                        .iter()
                        .map(|k| k.as_str().len() + size_of::<Class>())
                        .sum(),
                )?;
            }
            s.grow(
                head.members
                    .iter()
                    .map(|n| n.as_str().len() + size_of::<NamedIndividual>())
                    .sum(),
            )?;
            s.push(&mut out, head)?;
        }
    }
    // The classes that share a union, through any number of unions, in one order.
    let mut tmp = Held::new(s.meter);
    let mut names: Vec<Class> = Vec::new();
    for head in out
        .iter()
        .filter(|head| head.counted.is_none() && head.exprs.is_empty() && !head.classes.is_empty())
    {
        for class in &head.classes {
            tmp.grow(class.as_str().len(), s)?;
            tmp.reserve_vec(&mut names, 1, s)?;
            names.push(class.clone());
        }
    }
    sort(&mut names, s.limits)?;
    names.dedup();
    let at = |k: &Class| names.binary_search(k).unwrap_or(0);
    tmp.grow(names.len() * 4 * size_of::<usize>(), s)?;
    let mut group: Vec<usize> = (0..names.len()).collect();
    fn find(group: &mut [usize], mut x: usize) -> usize {
        while group[x] != x {
            group[x] = group[group[x]];
            x = group[x];
        }
        x
    }
    for head in out
        .iter()
        .filter(|head| head.counted.is_none() && head.exprs.is_empty() && !head.classes.is_empty())
    {
        if !s.spend(head.classes.len())? {
            return Ok(None);
        }
        let first = find(&mut group, at(&head.classes[0]));
        for class in &head.classes[1..] {
            let other = find(&mut group, at(class));
            group[other] = first;
        }
    }
    // the place of each class among the classes of its group, and the group's size
    let mut size = vec![0usize; names.len()];
    let mut place = vec![0usize; names.len()];
    for (x, place) in place.iter_mut().enumerate() {
        let root = find(&mut group, x);
        *place = size[root];
        size[root] += 1;
    }
    // Assign dense group IDs to each connected union component while preserving bit 0
    // (domain/range union vs class-inclusion union) so phase-breaking picks separate them.
    let mut dense_gid = vec![usize::MAX; names.len()];
    let mut next_gid = 0usize;
    for head in out
        .iter_mut()
        .filter(|head| head.counted.is_none() && head.exprs.is_empty() && !head.classes.is_empty())
    {
        let mut mine = Vec::new();
        s.reserve(&mut mine, head.classes.len())?;
        let first_root = find(&mut group, at(&head.classes[0]));
        if dense_gid[first_root] == usize::MAX {
            dense_gid[first_root] = next_gid;
            next_gid += 1;
        }
        let comp = dense_gid[first_root];
        head.group_id = (comp << 1) | (head.group_id & 1);
        for class in &head.classes {
            let x = at(class);
            let root = find(&mut group, x);
            mine.push((place[x], size[root]));
        }
        head.places = mine;
    }
    let mut mixed_gid: BTreeMap<Vec<C>, usize> = BTreeMap::new();
    for head in out
        .iter_mut()
        .filter(|head| head.counted.is_none() && !head.exprs.is_empty())
    {
        let comp = *mixed_gid.entry(head.exprs.clone()).or_insert_with(|| {
            let id = next_gid;
            next_gid += 1;
            id
        });
        head.group_id = (comp << 1) | (head.group_id & 1);
    }
    Ok(Some(out))
}

/// The axioms that are not Horn with each at-most restriction of a slot split into the
/// slot's parts and each of the first `guards` guarded inclusions under its guards, for
/// an upper bound's rewrite to strengthen the rest. `None` past the call's bounds.
#[allow(clippy::too_many_arguments)]
pub(super) fn parted(
    triggers: &[&K],
    slots: &Slots,
    heads: &[Head],
    plain: &Plain<'_>,
    pick: usize,
    shun: Option<(&Taxonomy, &Closure, &[u64])>,
    global_rot: Option<RotSpec<'_>>,
    mut root_alt: Option<(RootAltPick<'_>, &mut Vec<bool>)>,
    allow_dr_unions: bool,
    s: &Scratch<'_>,
) -> Result<Option<Vec<K>>, Error> {
    let mut out = MeteredAxioms::new(s.meter);
    let mut clause = 0usize;
    let guards = heads.len();
    let zone_count = plain.zones.len();
    if let Some((_, ref mut alt_zones)) = root_alt {
        alt_zones.clear();
        alt_zones.resize(zone_count, false);
    }
    let mut global_choices = match global_rot {
        Some(spec) => Some(compute_rot_choices(heads, spec, s)?),
        None => None,
    };
    let alt_rot_choices = match root_alt.as_ref() {
        Some((RootAltPick::Rot(spec), _)) => Some(compute_rot_choices(heads, *spec, s)?),
        _ => None,
    };
    // With A|B, B|C and C|D, a uniform choice imposes B or C even where
    // the endpoint A or D suffices. After trying both orders, prefer the
    // endpoint of an overlapping binary cover. Leave tied choices alone.
    if pick == 0
        && shun.is_none()
        && matches!(root_alt.as_ref(), Some((RootAltPick::Rot(_), _)))
        && let Some((choices, _)) = global_choices.as_mut()
    {
        let n = heads.len();
        let eligible = |h: &Head| {
            h.group_id & 1 == 0
                && h.classes.len() == 2
                && h.places.len() == 2
                && h.places[0].0 != h.places[1].0
                && h.counted.is_none()
                && h.exprs.is_empty()
                && h.members.is_empty()
        };
        if n <= 1024 && s.spend_and_poll(4 * n + 8 * n * n)? {
            for (i, h) in heads.iter().enumerate() {
                if i % 32 == 0 {
                    poll(s.limits)?;
                }
                if !eligible(h) || choices[i].is_some() {
                    continue;
                }
                let (a, b) = (h.places[0].0, h.places[1].0);
                let mut shared = [false; 2];
                for (j, k) in heads.iter().enumerate() {
                    if j % 32 == 0 {
                        poll(s.limits)?;
                    }
                    if k.group_id != h.group_id || !eligible(k) {
                        continue;
                    }
                    let (c, d) = (k.places[0].0, k.places[1].0);
                    shared[0] |= (c == a && d != b) || (d == a && c != b);
                    shared[1] |= (c == b && d != a) || (d == b && c != a);
                }
                if shared[0] != shared[1] {
                    choices[i] = Some(RotChoice::Class(&h.classes[usize::from(shared[0])]));
                }
            }
        }
    }
    let pick_global_class = |c: usize| -> Option<C> {
        if let Some(Some(choice)) = global_choices.as_ref().and_then(|(v, _)| v.get(c)) {
            return Some(choice.to_expr());
        }
        heads[c].chosen(pick, shun).map(|k| C::Class(k.clone()))
    };
    let pick_global_expr = |c: usize| -> Option<C> {
        if let Some(Some(choice)) = global_choices.as_ref().and_then(|(v, _)| v.get(c)) {
            return Some(choice.to_expr());
        }
        heads[c].chosen_expr(pick, shun).cloned()
    };
    let pick_alt_class = |c: usize, mode: RootAltPick<'_>| -> Option<C> {
        match mode {
            RootAltPick::Shun(rt, rr, rbits) => heads[c]
                .chosen(pick, Some((rt, rr, rbits)))
                .map(|k| C::Class(k.clone())),
            RootAltPick::Rot(_) => alt_rot_choices
                .as_ref()
                .and_then(|(v, _)| v.get(c))
                .and_then(|o| o.map(RotChoice::to_expr)),
        }
    };
    let pick_alt_expr = |c: usize, mode: RootAltPick<'_>| -> Option<C> {
        match mode {
            RootAltPick::Shun(rt, rr, rbits) => {
                heads[c].chosen_expr(pick, Some((rt, rr, rbits))).cloned()
            }
            RootAltPick::Rot(_) => alt_rot_choices
                .as_ref()
                .and_then(|(v, _)| v.get(c))
                .and_then(|o| o.map(RotChoice::to_expr)),
        }
    };
    let allow_alt = root_alt.is_some();
    let under = |clause: usize,
                 few: bool,
                 left: &[C],
                 more: Option<C>,
                 right: &C,
                 done: &mut Vec<K>,
                 tmp: &mut Held<'_>|
     -> Result<(), Error> {
        let z = plain.zone_of_clause[clause].expect("non-isolated zone");
        let mut arity = 1usize;
        let mut bytes = dl_reduce::ce_retained_bytes(right);
        for e in left.iter().chain(&more) {
            arity = arity.saturating_add(match e {
                C::ObjectIntersectionOf(cs) => cs.len(),
                _ => 1,
            });
            bytes = bytes.saturating_add(dl_reduce::ce_retained_bytes(e));
        }
        let tree = dl_reduce::btree_set_bytes::<C>(arity).saturating_add(MARK_BYTES);
        let spans = (plain.zones[z].all_few == few).then(|| spans_of(z, zone_count));
        for range in std::iter::once(None).chain(spans.into_iter().flatten().map(Some)) {
            poll(s.limits)?;
            tmp.reserve_vec(done, 1, s)?;
            tmp.grow(tree.saturating_add(bytes), s)?;
            let g = match range {
                None => guard(z, few),
                Some((lo, hi)) => span(lo, hi),
            };
            let with = left.iter().cloned().chain([g]).chain(more.clone());
            done.push(K::SubClassOf(and(with), right.clone()));
        }
        // A root alternate consumes the left operand and a second head choice.
        // The input hold below covers both operands, including a distinct choice.
        if allow_alt {
            tmp.reserve_vec(done, 1, s)?;
            tmp.grow(tree.saturating_add(dl_reduce::ce_retained_bytes(right)), s)?;
        }
        Ok(())
    };
    for &ax in triggers {
        let mut tmp = Held::new(s.meter);
        let mut done = Vec::new();
        // Hold the input copies and proxy before splitting the left side or
        // selecting either disjunct. An equivalence reads each operand twice.
        let mut visited = 0;
        let mut tick = |n| {
            visited += n;
            if visited >= RANGE_POLL_STEP {
                visited = 0;
                poll(s.limits)?;
            }
            Ok::<(), Error>(())
        };
        let input = dl_reduce::axiom_retained_heap_bytes_poll(ax, &mut tick)?;
        let (bytes, capacity) = match ax {
            K::EquivalentClasses(_) => (input.saturating_mul(2), 1),
            K::DisjointUnion(k, cs) => (
                input
                    .saturating_mul(4)
                    .saturating_add(k.as_str().len().saturating_mul(cs.len()))
                    .saturating_add(dl_reduce::btree_set_bytes::<C>(cs.len()).saturating_mul(2)),
                cs.len().saturating_add(2),
            ),
            _ => (input, 1),
        };
        tmp.grow(bytes.saturating_add(2 * MARK_BYTES), s)?;
        tmp.reserve_vec(&mut done, capacity, s)?;
        let mut part_hold = Held::new(s.meter);
        let mut stopped = None;
        let mut admit_parts = |bytes| match part_hold.grow(bytes, s) {
            Ok(()) => Some(()),
            Err(e) => {
                stopped = Some(e);
                None
            }
        };
        let mut walk = Walk {
            admit_extra: &mut admit_parts,
            slots,
            plain: None,
            root_alt: None,
            holder: None,
            left: EXPR_NODES,
            changed: false,
        };
        let read = if clause < guards
            && let Some(dru) = domain_range_union(ax, allow_dr_unions, !slots.is_empty())
        {
            walk.changed = true;
            let r = dru.range();
            let chosen = if cover(r).is_some() {
                pick_global_class(clause)
            } else {
                pick_global_expr(clause)
            };
            let ok = match chosen {
                Some(right) => {
                    let proxy = dom_proxy(clause);
                    match dru {
                        DomainRangeUnion::ObjDomain(prop, _) => {
                            done.push(K::ObjectPropertyDomain(prop.clone(), proxy.clone()));
                        }
                        DomainRangeUnion::ObjRange(prop, _) => {
                            done.push(K::ObjectPropertyRange(prop.clone(), proxy.clone()));
                        }
                        DomainRangeUnion::DataDomain(prop, _) => {
                            done.push(K::DataPropertyDomain(prop.clone(), proxy.clone()));
                        }
                    }
                    under(
                        clause,
                        false,
                        std::slice::from_ref(&proxy),
                        None,
                        &right,
                        &mut done,
                        &mut tmp,
                    )?;
                    if let Some((mode, ref mut alt_zones)) = root_alt {
                        let alt = if cover(r).is_some() {
                            pick_alt_class(clause, mode)
                        } else {
                            pick_alt_expr(clause, mode)
                        };
                        if let Some(alt_right) = alt
                            && alt_right != right
                        {
                            let z = plain.zone_of_clause[clause].expect("non-isolated zone");
                            alt_zones[z] = true;
                            done.push(K::SubClassOf(and([proxy, root_guard(z)]), alt_right));
                        }
                    }
                    Some(())
                }
                None => None,
            };
            clause += 1;
            ok
        } else {
            match inclusions(ax) {
                Some(read) => {
                    let mut all = Some(());
                    for (l, r) in read {
                        tmp.reserve_vec(&mut done, 1, s)?;
                        let count = if clause < guards { counted(l, r) } else { None };
                        if let Some(count) = count {
                            walk.changed = true;
                            let mut left = Vec::new();
                            for e in &count.rest {
                                match walk.split(e, false) {
                                    Some(e) => left.push(e),
                                    None => all = None,
                                }
                            }
                            // an element of a guard with a successor has more than the
                            // definition counts, and one of the other guard has one at most
                            if let Some(n) = count.more() {
                                // The input holds one restriction. Its existential
                                // guard needs a second property and boxed filler.
                                let filler = match count.filler.as_deref() {
                                    Some(f) => dl_reduce::ce_retained_bytes_poll(f, &mut tick)?,
                                    None => crate::vocab::OWL_THING.len(),
                                };
                                tmp.grow(
                                    count
                                        .property
                                        .named()
                                        .as_str()
                                        .len()
                                        .saturating_add(size_of::<C>())
                                        .saturating_add(filler),
                                    s,
                                )?;
                                let more = C::ObjectMinCardinality(
                                    n,
                                    count.property.clone(),
                                    count.filler.clone(),
                                );
                                let some = C::ObjectSomeValuesFrom(
                                    count.property.clone(),
                                    count.filler.clone().unwrap_or_else(|| Box::new(thing())),
                                );
                                under(
                                    clause,
                                    false,
                                    &left,
                                    Some(some),
                                    &more,
                                    &mut done,
                                    &mut tmp,
                                )?;
                            }
                            if count.few() {
                                let few = C::ObjectMaxCardinality(
                                    1,
                                    count.property.clone(),
                                    count.filler.clone(),
                                );
                                under(clause, true, &left, None, &few, &mut done, &mut tmp)?;
                            }
                            clause += 1;
                            continue;
                        }
                        let Some(l) = walk.split(l, false) else {
                            all = None;
                            continue;
                        };
                        let lhs_guarded = |l: C, clause: usize, done: &mut Vec<K>| -> C {
                            if matches!(
                                &l,
                                C::ObjectSomeValuesFrom(_, f)
                                    if matches!(f.as_ref(), C::Class(k) if k.as_str() == crate::vocab::OWL_THING)
                            ) {
                                let proxy = dom_proxy(clause);
                                done.push(K::SubClassOf(l, proxy.clone()));
                                proxy
                            } else {
                                l
                            }
                        };
                        if clause < guards && cover(r).is_some() {
                            // an element of the guard takes the disjunct of the bound's pick
                            walk.changed = true;
                            match pick_global_class(clause) {
                                Some(right) => {
                                    if let Some(iso) = &plain.isolated_lhs[clause] {
                                        tmp.grow(
                                            iso.as_str().len().saturating_add(
                                                dl_reduce::ce_retained_bytes(&right),
                                            ),
                                            s,
                                        )?;
                                        let iso_right = if let Some((mode, _)) = &root_alt {
                                            pick_alt_class(clause, *mode).unwrap_or(right)
                                        } else {
                                            right
                                        };
                                        done.push(K::SubClassOf(probe(iso), iso_right));
                                    } else {
                                        let l = lhs_guarded(l, clause, &mut done);
                                        under(
                                            clause,
                                            false,
                                            std::slice::from_ref(&l),
                                            None,
                                            &right,
                                            &mut done,
                                            &mut tmp,
                                        )?;
                                        if let Some((mode, ref mut alt_zones)) = root_alt
                                            && let Some(alt_right) = pick_alt_class(clause, mode)
                                            && alt_right != right
                                        {
                                            let z = plain.zone_of_clause[clause]
                                                .expect("non-isolated zone");
                                            alt_zones[z] = true;
                                            done.push(K::SubClassOf(
                                                and([l, root_guard(z)]),
                                                alt_right,
                                            ));
                                        }
                                    }
                                }
                                None => all = None,
                            }
                            clause += 1;
                            continue;
                        }
                        if !slots.is_empty() && clause < guards && mixed_cover(r).is_some() {
                            walk.changed = true;
                            match pick_global_expr(clause) {
                                Some(right) => {
                                    let l = lhs_guarded(l, clause, &mut done);
                                    under(
                                        clause,
                                        false,
                                        std::slice::from_ref(&l),
                                        None,
                                        &right,
                                        &mut done,
                                        &mut tmp,
                                    )?;
                                    if let Some((mode, ref mut alt_zones)) = root_alt
                                        && let Some(alt_right) = pick_alt_expr(clause, mode)
                                        && alt_right != right
                                    {
                                        let z = plain.zone_of_clause[clause]
                                            .expect("non-isolated zone");
                                        alt_zones[z] = true;
                                        done.push(K::SubClassOf(
                                            and([l, root_guard(z)]),
                                            alt_right,
                                        ));
                                    }
                                }
                                None => all = None,
                            }
                            clause += 1;
                            continue;
                        }
                        if !slots.is_empty() && clause < guards && enum_cover(r).is_some() {
                            // an element of the guard takes the named individual of the bound's pick
                            walk.changed = true;
                            match heads[clause].chosen_member(pick) {
                                Some(ind) => {
                                    let right = C::ObjectOneOf(
                                        [Individual::Named(ind.clone())].into_iter().collect(),
                                    );
                                    let l = lhs_guarded(l, clause, &mut done);
                                    under(clause, false, &[l], None, &right, &mut done, &mut tmp)?;
                                }
                                None => all = None,
                            }
                            clause += 1;
                            continue;
                        }
                        match walk.split(r, true) {
                            Some(r) => done.push(K::SubClassOf(l, r)),
                            None => all = None,
                        }
                    }
                    all
                }
                None => rewritten(ax, &mut |e, pos| walk.split(e, pos), &mut done),
            }
        };
        let (left, changed) = (walk.left, walk.changed);
        if let Some(e) = stopped {
            return Err(e);
        }
        if !s.spend(1 + EXPR_NODES - left)? || read.is_none() {
            return Ok(None);
        }
        if !changed {
            drop(done);
            out.push(ax.clone(), s)?;
            continue;
        }
        for k in done {
            out.push(k, s)?;
        }
    }
    // Transfer the admitted vector and its operand charges to the caller.
    out.heap = 0;
    Ok(Some(std::mem::take(&mut out.axioms)))
}

/// The nodes below the nodes of `from` in a taxonomy with the children `kids`, sorted,
/// without the bottom node. `None` past the call's bound on rows.
fn descendants(
    from: &[usize],
    kids: &[Vec<u32>],
    bottom: usize,
    seen: &mut [u32],
    stamp: u32,
    s: &Scratch<'_>,
) -> Result<Option<Vec<u32>>, Error> {
    let mut out = Vec::new();
    let mut stack: Vec<u32> = Vec::new();
    for &x in from {
        if !s.spend(1)? {
            return Ok(None);
        }
        if x != bottom && seen[x] != stamp {
            seen[x] = stamp;
            s.push(&mut stack, x as u32)?;
        }
    }
    while let Some(x) = stack.pop() {
        if !s.spend(1)? {
            return Ok(None);
        }
        s.push(&mut out, x)?;
        for &k in &kids[x as usize] {
            if !s.spend(1)? {
                return Ok(None);
            }
            if k as usize != bottom && seen[k as usize] != stamp {
                seen[k as usize] = stamp;
                s.reserve(&mut stack, 1)?;
                stack.push(k);
            }
        }
    }
    sort(&mut out, s.limits)?;
    Ok(Some(out))
}

/// Visit only named ranges reached from slots by stated property inclusions
/// and equivalences. Borrow the properties so a long IRI is never copied for
/// each edge. The caller releases the whole graph before opening the zones.
fn slot_ranges(
    slots: &Slots,
    base: &[&K],
    s: &Scratch<'_>,
    mut visit: impl FnMut(&Class) -> Result<bool, Error>,
) -> Result<bool, Error> {
    // An inclusion also relates the two inverse expressions. The direction
    // changes exactly when one endpoint is inverted, in either traversal.
    fn inverse(p: &ObjectPropertyExpression) -> bool {
        matches!(p, ObjectPropertyExpression::InverseOf(_))
    }
    let mut edges: FxHashMap<&ObjectProperty, Vec<(&ObjectProperty, bool)>> = FxHashMap::default();
    let mut ranges = Vec::new();
    for &ax in base {
        if !s.spend(1)? {
            return Ok(false);
        }
        match ax {
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(a), b) => {
                s.push(
                    s.hash_map_entry(&mut edges, a.named())?,
                    (b.named(), inverse(a) != inverse(b)),
                )?;
            }
            K::EquivalentObjectProperties(ps) => {
                let mut members = ps.iter();
                let Some(first) = members.next() else {
                    continue;
                };
                for other in members {
                    if !s.spend(2)? {
                        return Ok(false);
                    }
                    let flip = inverse(first) != inverse(other);
                    s.push(
                        s.hash_map_entry(&mut edges, first.named())?,
                        (other.named(), flip),
                    )?;
                    s.push(
                        s.hash_map_entry(&mut edges, other.named())?,
                        (first.named(), flip),
                    )?;
                }
            }
            K::ObjectPropertyRange(p, C::Class(k)) => s.push(&mut ranges, (p, k))?,
            _ => {}
        }
    }
    let mut reached = FxHashSet::default();
    let mut stack = Vec::new();
    for slot in &slots.list {
        if !s.spend(1)? {
            return Ok(false);
        }
        let role = (slot.property.named(), inverse(&slot.property));
        if s.hash_set_insert(&mut reached, role)? {
            s.push(&mut stack, role)?;
        }
    }
    while let Some((p, direction)) = stack.pop() {
        if !s.spend(1)? {
            return Ok(false);
        }
        if let Some(next) = edges.get(p) {
            for &(name, flip) in next {
                let q = (name, direction ^ flip);
                if !s.spend(1)? {
                    return Ok(false);
                }
                if s.hash_set_insert(&mut reached, q)? {
                    s.push(&mut stack, q)?;
                }
            }
        }
    }
    for (p, k) in ranges {
        if !s.spend(1)? || (reached.contains(&(p.named(), inverse(p))) && !visit(k)?) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Share the work and polling cadence across rows, even for declarations
/// and short witness assertions. The per-expression limit only decides
/// whether to abandon the isolation optimization.
fn count_isolation<'a>(
    input: impl Iterator<Item = &'a K>,
    counts: &mut BTreeMap<&Class, usize>,
    s: &Scratch<'_>,
) -> Result<(), ScanStop> {
    let count = |root: &C, counts: &mut BTreeMap<&Class, usize>| {
        let mut steps = 0;
        if s.expr_any(root, |e| {
            steps += 1;
            if let C::Class(c) = e
                && let Some(n) = counts.get_mut(c)
            {
                *n += 1;
            }
            Ok(steps > EXPR_NODES)
        })? {
            // No class is eligible when the scan is incomplete.
            counts.clear();
        }
        Ok::<(), ScanStop>(())
    };
    for ax in input {
        s.scan_step()?;
        match ax {
            K::SubClassOf(a, b) => {
                count(a, counts)?;
                count(b, counts)?;
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    count(c, counts)?;
                }
            }
            K::DisjointUnion(_, cs) | K::DisjointClasses(cs) => {
                if let K::DisjointUnion(c, _) = ax {
                    counts.remove(c);
                }
                for c in cs {
                    count(c, counts)?;
                }
            }
            K::ClassAssertion(c, _)
            | K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::HasKey(c, ..) => count(c, counts)?,
            _ => {}
        }
        if counts.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Reads from the lower bound's taxonomy and rows which classes take the marks of the
/// slots and of the guarded inclusions `heads` from an axiom. `None` past the call's
/// bound on rows.
#[allow(clippy::too_many_arguments)]
pub(super) fn plain<'a>(
    slots: &'a Slots,
    heads: &[Head],
    held: &[&K],
    base_len: usize,
    triggers: &[&K],
    tax: &'a Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    s: &Scratch<'_>,
) -> Result<Option<Plain<'a>>, Error> {
    let mark = s.meter.mark();
    let result = plain_inner(
        slots,
        heads,
        held,
        base_len,
        triggers,
        tax,
        rows,
        individuals,
        types,
        s,
    );
    if !matches!(result, Ok(Some(_))) {
        s.meter.settle(mark, 0, 0);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn plain_inner<'a>(
    slots: &'a Slots,
    heads: &[Head],
    held: &[&K],
    base_len: usize,
    triggers: &[&K],
    tax: &'a Taxonomy,
    rows: &Closure,
    individuals: &[&NamedIndividual],
    types: &[u64],
    s: &Scratch<'_>,
) -> Result<Option<Plain<'a>>, Error> {
    let n = tax.nodes().len();
    if n >= u32::MAX as usize / 2 {
        return Ok(None);
    }
    let slot_count = slots.list.len();
    s.grow(n * (3 + size_of::<u32>() + size_of::<Vec<u32>>()) + slot_count * slot_count)?;
    let (top, bottom) = (rows.top as usize, rows.bottom as usize);
    // A table of the names when the taxonomy is long. The marks of every axiom ask for
    // the nodes of its classes, and a refusal of the table's bytes leaves them the search
    // of the sorted names.
    let names = match NameIndex::bytes(tax) {
        Some(bytes) if tax.lookup_entries().len() >= NAMES && s.meter.grow(bytes) => {
            let built = NameIndex::build(tax, &mut || poll(s.limits))?;
            if built.is_none() {
                s.meter.free(bytes);
            }
            built
        }
        _ => None,
    };
    let node_of = |k: &Class| match &names {
        Some(names) => names.node_of(tax, k),
        None => tax.node_of(k),
    };
    let node = |k: &Class| node_of(k).filter(|&x| x != bottom);
    // the nodes above a node, itself among them
    let up = |x: usize| std::iter::once(x).chain(rows.above[x].iter().map(|&m| m as usize));
    // the children of each node
    let mut kids: Vec<Vec<u32>> = vec![Vec::new(); n];
    for (x, node) in tax.nodes().iter().enumerate() {
        if !s.spend(1 + node.parents.len())? {
            return Ok(None);
        }
        for &p in &node.parents {
            s.push(&mut kids[p], x as u32)?;
        }
    }
    let made_roles = forward_only_made_roles(slots, held, triggers, s)?;
    let mut seen = vec![0u32; n];
    let mut stamp = 0u32;
    let mut above = vec![false; n];
    if made_roles.is_none() {
        above[top] = true;
        for slot in &slots.list {
            let Some(x) = node(&slot.filler) else {
                continue;
            };
            if !s.spend(1 + rows.above[x].len())? {
                return Ok(None);
            }
            for m in up(x) {
                above[m] = true;
            }
        }
    }
    // Preserve the existing heuristic for a clash in the Horn base. A
    // disjointness from an expanded cover can separate only fillers that
    // the lower bound places on its two different sides.
    let mut extra_parts = ExtraParts::default();
    let mark = s.meter.mark();
    let mut retained = 0usize;
    let grouped = (|| -> Result<bool, Error> {
        if slots.is_empty() {
            return Ok(true);
        }
        let mut has_clashes = false;
        for &ax in &held[..base_len] {
            if !s.spend(1)? {
                return Ok(false);
            }
            match ax {
                K::DisjointClasses(_) | K::DisjointUnion(..) => has_clashes = true,
                K::SubClassOf(_, r) => has_clashes = is(r, crate::vocab::OWL_NOTHING),
                K::EquivalentClasses(cs) => {
                    for c in cs {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        if is(c, crate::vocab::OWL_NOTHING) {
                            has_clashes = true;
                            break;
                        }
                    }
                }
                _ => {}
            }
            if has_clashes {
                break;
            }
        }
        // Index each generated side by its lower node. Only members under
        // the opposite side of a reached pair can disqualify a bucket.
        #[derive(Default)]
        struct Side {
            opposite: Vec<u32>,
            group: Option<(usize, usize)>,
            occupied: u32,
            // Only occupied buckets contain members of the current group.
            members: Vec<Vec<u32>>,
        }
        let mut disjoint: FxHashMap<u32, Side> = FxHashMap::default();
        // Keep the distinct keys packed so visiting one costs one step
        // regardless of the hash table's spare capacity.
        let mut side_ids = Vec::new();
        if !has_clashes {
            for &ax in triggers {
                if !s.spend(1)? {
                    return Ok(false);
                }
                if let K::DisjointClasses(cs) = ax
                    && let [C::Class(a), C::Class(b)] = cs.as_slice()
                    && let (Some(a), Some(b)) = (node(a), node(b))
                {
                    let (a, b) = (a as u32, b as u32);
                    if !s.spend(2)? {
                        return Ok(false);
                    }
                    for (x, y) in [(a, b), (b, a)] {
                        let side = s.hash_map_entry(&mut disjoint, x)?;
                        if side.opposite.is_empty() {
                            s.push(&mut side_ids, x)?;
                        }
                        s.push(&mut side.opposite, y)?;
                    }
                }
            }
            if disjoint.is_empty() {
                return Ok(true);
            }
        }
        type SlotEntry = (usize, Option<usize>, Vec<u32>, bool);
        let mut by_prop: FxHashMap<&ObjectPropertyExpression, Vec<SlotEntry>> =
            FxHashMap::default();
        let mut holders = Vec::new();
        for (a, slot) in slots.list.iter().enumerate() {
            if !s.spend(1)? {
                return Ok(false);
            }
            let below_holders = if slot.open {
                Vec::new()
            } else {
                holders.clear();
                for k in &slot.holders {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    if let Some(x) = node(k) {
                        s.push(&mut holders, x)?;
                    }
                }
                stamp += 1;
                let Some(desc) = descendants(&holders, &kids, bottom, &mut seen, stamp, s)? else {
                    return Ok(false);
                };
                desc
            };
            let entries = s.hash_map_entry(&mut by_prop, &slot.property)?;
            s.push(entries, (a, node(&slot.filler), below_holders, slot.open))?;
        }
        // The tuple order preserves the old holder, slot and filler order
        // without allocating a separate container for every holder.
        let mut triples = Vec::new();
        let mut stack = Vec::new();
        for &ax in held.iter().chain(triggers) {
            if !s.spend(1)? {
                return Ok(false);
            }
            let Some(read) = inclusions(ax) else { continue };
            for (l, r) in read {
                if !s.spend(1)? {
                    return Ok(false);
                }
                let C::Class(hc) = l else { continue };
                let Some(h) = node(hc) else { continue };
                stack.clear();
                s.push(&mut stack, r)?;
                for _ in 0..CONJUNCTS {
                    let Some(e) = stack.pop() else { break };
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    match e {
                        C::ObjectIntersectionOf(cs) => {
                            for c in cs {
                                if !s.spend(1)? {
                                    return Ok(false);
                                }
                                s.push(&mut stack, c)?;
                            }
                        }
                        C::ObjectSomeValuesFrom(p, f) => {
                            let C::Class(fc) = f.as_ref() else { continue };
                            let Some(entries) = by_prop.get(p) else {
                                continue;
                            };
                            let Some(fn_id) = node(fc) else { continue };
                            for &(a, filler, ref below, open) in entries {
                                if !s.spend(1)? {
                                    return Ok(false);
                                }
                                if (open || below.binary_search(&(h as u32)).is_ok())
                                    && filler.is_some_and(|id| rows.has(fn_id as u32, id as u32))
                                {
                                    s.push(&mut triples, (h, a, fn_id))?;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let mut charge_sort = |n| match s.spend(n) {
            Ok(true) => Ok(()),
            Ok(false) => Err(None),
            Err(e) => Err(Some(e)),
        };
        if let Err(stop) = dl_rules::sort_polled(&mut triples, &mut charge_sort) {
            return stop.map_or(Ok(false), Err);
        }
        let mut sides_sorted = false;
        let mut buckets: [Vec<u32>; PARTS as usize] = std::array::from_fn(|_| Vec::new());
        let mut reached = Vec::new();
        let mut previous = None;
        for (h, a, fn_id) in triples {
            if !s.spend(1)? {
                return Ok(false);
            }
            if previous == Some((h, a, fn_id)) {
                continue;
            }
            if !matches!(previous, Some((x,y,_)) if (x,y) == (h,a)) {
                for bucket in &mut buckets {
                    bucket.clear();
                }
            }
            previous = Some((h, a, fn_id));
            let slot = &slots.list[a];
            if slot.parts < 2 {
                continue;
            }
            let f = fn_id as u32;
            let parts = slot.parts as usize;
            let chosen = if has_clashes {
                let mut chosen = 0;
                'bucket: for (bi, members) in buckets[..parts].iter().enumerate() {
                    for &prev in members {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        if !rows.has(f, prev) && !rows.has(prev, f) {
                            continue 'bucket;
                        }
                    }
                    chosen = bi;
                    break;
                }
                s.push(&mut buckets[chosen], f)?;
                chosen
            } else {
                let group = Some((h, a));
                // One bit per part. Once a bucket is blocked, no other
                // member of it can change the choice.
                let mut blocked = 0u32;
                reached.clear();
                // The same wide filler can occur under many holders and
                // slots. Intersect from the smaller side, counting self and
                // including top even when it is absent from the stored row.
                let (mut self_side, mut top_side) = (None, None);
                if side_ids.len() <= rows.above[fn_id].len() + 1 {
                    // Match the row walk's order. A side visited earlier can
                    // block a bucket and spare a long scan of its members.
                    if !sides_sorted {
                        if let Err(stop) = dl_rules::sort_polled(&mut side_ids, &mut charge_sort) {
                            return stop.map_or(Ok(false), Err);
                        }
                        sides_sorted = true;
                    }
                    for &x in &side_ids {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        if x == rows.top {
                            top_side = Some(x);
                        } else if x == f {
                            self_side = Some(x);
                        } else if rows.has(f, x) {
                            s.push(&mut reached, x)?;
                        }
                    }
                } else {
                    for x in up(fn_id).filter(|&x| x != top).chain([top]) {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        if disjoint.contains_key(&(x as u32)) {
                            s.push(&mut reached, x as u32)?;
                        }
                    }
                }
                let ordered = self_side
                    .into_iter()
                    .chain(reached.iter().copied())
                    .chain(top_side);
                for x in ordered.clone() {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    for y in &disjoint[&x].opposite {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        let other = &disjoint[y];
                        if other.group != group {
                            continue;
                        }
                        // A conflict rules out its bucket immediately. Never
                        // walk the rest of that bucket to get to another one.
                        let mut pending = other.occupied & !blocked;
                        while pending != 0 {
                            if !s.spend(1)? {
                                return Ok(false);
                            }
                            let bucket = pending.trailing_zeros();
                            pending &= pending - 1;
                            for &prev in &other.members[bucket as usize] {
                                if !s.spend(1)? {
                                    return Ok(false);
                                }
                                if !rows.has(f, prev) && !rows.has(prev, f) {
                                    blocked |= 1 << bucket;
                                    break;
                                }
                            }
                        }
                    }
                }
                let chosen = (0..slot.parts)
                    .find(|&i| blocked & (1 << i) == 0)
                    .unwrap_or(0);
                for x in ordered {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    let side = s.hash_map_entry(&mut disjoint, x)?;
                    if side.group != group {
                        side.group = group;
                        side.occupied = 0;
                    }
                    // Allocate only as far as a used bucket. Reuse its storage
                    // across holders and slots, clearing it on first use.
                    let bucket = chosen as usize;
                    while side.members.len() <= bucket {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        s.push(&mut side.members, Vec::new())?;
                    }
                    if side.occupied & (1 << chosen) == 0 {
                        side.members[bucket].clear();
                        side.occupied |= 1 << chosen;
                    }
                    s.push(&mut side.members[bucket], f)?;
                }
                chosen as usize
            };
            if chosen == 0 {
                continue;
            }
            let before = s.meter.mark();
            let parts = s.hash_map_entry(&mut extra_parts, &slot.property)?;
            // Two slots over this role can choose the same holder and
            // filler. Overwrite in place even when the table is full.
            *s.hash_map_entry(parts, (h, fn_id))? = (a, (chosen + 1) as u32);
            retained = retained.saturating_add(s.meter.mark().saturating_sub(before));
            if made_roles.is_none() {
                // A later witness can merge with another one below its
                // filler. Withhold the part-one mark there and above it.
                stamp += 1;
                let start = s.meter.mark();
                let Some(desc) = descendants(&[fn_id], &kids, bottom, &mut seen, stamp, s)? else {
                    return Ok(false);
                };
                for d in desc {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    if !above[d as usize] {
                        for m in up(d as usize) {
                            if !s.spend(1)? {
                                return Ok(false);
                            }
                            above[m] = true;
                        }
                    }
                }
                s.meter.settle(start, 0, 0);
            }
        }
        Ok(true)
    })();
    s.meter.settle(
        mark,
        0,
        if matches!(grouped, Ok(true)) {
            retained
        } else {
            0
        },
    );
    if !grouped? {
        return Ok(None);
    }
    // A positive existential can type a later witness through its role's
    // range. Keep those guards on probes and creation sites.
    let mut ranges = Vec::new();
    if !slots.is_empty() && !s.spend(heads.len())? {
        return Ok(None);
    }
    if !slots.is_empty() && covers(heads) {
        // Only ranges of the counted role and its stated superproperties
        // can send its later witness back to part one by this route. Withhold
        // made there before propagating through guarded union heads. Other
        // ranges still open their zones below.
        if made_roles.is_none() {
            let mark = s.meter.mark();
            let result = slot_ranges(slots, &held[..base_len], s, |k| {
                if let Some(x) = node(k)
                    && !above[x]
                {
                    for m in up(x) {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        above[m] = true;
                    }
                }
                Ok(true)
            });
            s.meter.settle(mark, 0, 0);
            if !result? {
                return Ok(None);
            }
        }
        stamp += 1;
        for &ax in &held[..base_len] {
            if !s.spend(1)? {
                return Ok(None);
            }
            if let K::ObjectPropertyRange(_, C::Class(k)) = ax
                && let Some(x) = node(k)
                && seen[x] != stamp
            {
                for m in up(x) {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if seen[m] != stamp {
                        seen[m] = stamp;
                        s.push(&mut ranges, m as u32)?;
                    }
                }
            }
        }
    }
    // A later witness of a slot can enter a disjunct of a guarded union whose left side
    // it may hold. That disjunct must not state `made` by an axiom, or the witness takes
    // both part one and its own later part.
    if made_roles.is_none() && !slots.list.is_empty() {
        loop {
            let mut grew = false;
            for head in heads {
                if head.counted.is_some() {
                    continue;
                }
                if !s.spend(1 + head.lhs.len() + head.classes.len())? {
                    return Ok(None);
                }
                let reachable = head.lhs.iter().all(|k| match tax.node_of(k) {
                    Some(x) => x != bottom && above[x],
                    None => true,
                });
                if !reachable {
                    continue;
                }
                for d in &head.classes {
                    let Some(x) = node(d) else { continue };
                    if above[x] {
                        continue;
                    }
                    if !s.spend(1 + rows.above[x].len())? {
                        return Ok(None);
                    }
                    for m in up(x) {
                        if !above[m] {
                            above[m] = true;
                            grew = true;
                        }
                    }
                }
            }
            if !grew {
                break;
            }
        }
    }
    // For mixed guarded unions containing existential disjuncts `∃q.F`, collect named
    // classes `H` that `held` places below `∃q.F'` with `F' ⊑ F` in the lower bound so
    // those classes also sit in `below` and take no guard.
    let mut exist_held = Held::new(s.meter);
    let mut exist_disj_targets: Vec<(&ObjectPropertyExpression, usize, usize)> = Vec::new();
    let mut exist_scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    for (hi, head) in heads.iter().enumerate() {
        exist_scan.step()?;
        for expr in &head.exprs {
            exist_scan.step()?;
            if let C::ObjectSomeValuesFrom(q, f) = expr
                && let C::Class(fk) = f.as_ref()
                && let Some(fn_id) = node(fk)
            {
                exist_held.push_vec(&mut exist_disj_targets, (q, fn_id, hi), s)?;
            }
        }
    }
    let mut head_exist_holders: Vec<Vec<usize>> = Vec::new();
    if !exist_disj_targets.is_empty() {
        exist_held.reserve_vec(&mut head_exist_holders, heads.len(), s)?;
        head_exist_holders.resize_with(heads.len(), Vec::new);
        #[cfg(test)]
        WALK_PHASE.set(Some(WalkPhase::MixedUnion));
        for &ax in held {
            exist_scan.step()?;
            let mut scan_rhs =
                |h: usize, r: &C, exist_scan: &mut TerminologyScan<'_>| -> Result<(), Error> {
                    let mut stack_held = Held::new(s.meter);
                    let mut stack: Vec<&C> = Vec::new();
                    stack_held.push_vec(&mut stack, r, s)?;
                    let mut steps = 0usize;
                    while let Some(e) = stack.pop() {
                        exist_scan.step()?;
                        steps += 1;
                        if steps > CONJUNCTS {
                            break;
                        }
                        match e {
                            C::ObjectIntersectionOf(cs) => {
                                for c in cs {
                                    exist_scan.step()?;
                                    stack_held.push_vec(&mut stack, c, s)?;
                                }
                            }
                            C::ObjectSomeValuesFrom(p, f) => {
                                let C::Class(fk) = f.as_ref() else { continue };
                                let Some(fn_id) = node(fk) else { continue };
                                for &(q, target_f, hi) in &exist_disj_targets {
                                    exist_scan.step()?;
                                    if p == q && rows.has(fn_id as u32, target_f as u32) {
                                        exist_held.push_vec(&mut head_exist_holders[hi], h, s)?;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(())
                };
            match ax {
                K::SubClassOf(C::Class(hc), r) => {
                    if let Some(h) = node(hc) {
                        scan_rhs(h, r, &mut exist_scan)?;
                    }
                }
                K::EquivalentClasses(_) => {
                    if let Some(read) = inclusions(ax) {
                        for (l, r) in read {
                            exist_scan.step()?;
                            if let C::Class(hc) = l
                                && let Some(h) = node(hc)
                            {
                                scan_rhs(h, r, &mut exist_scan)?;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        #[cfg(test)]
        WALK_PHASE.set(None);
    } else {
        exist_held.reserve_vec(&mut head_exist_holders, heads.len(), s)?;
        head_exist_holders.resize_with(heads.len(), Vec::new);
    }
    // Count occurrences of candidate pure-union LHS classes across all base and trigger
    // axioms (excluding declarations) so isolated union definitions `X ≡ D1 ⊔ … ⊔ Dk` whose
    // LHS appears in no other ontology axiom can be guarded directly on `probe(X)` without
    // allocating a global zone or span guard.
    let mut iso_counts: BTreeMap<&Class, usize> = BTreeMap::new();
    let mut iso_held = Held::new(s.meter);
    iso_held.grow(dl_reduce::btree_map_bytes::<&Class, usize>(heads.len()), s)?;
    for head in heads {
        if head.counted.is_none()
            && head.exprs.is_empty()
            && head.members.is_empty()
            && head.lhs.len() == 1
        {
            let x = &head.lhs[0];
            if let Some(nx) = node(x)
                && nx != top
                && tax.nodes()[nx].classes.len() == 1
            {
                iso_counts.entry(x).or_insert(0);
            }
        }
    }
    if !iso_counts.is_empty() {
        #[cfg(test)]
        WALK_PHASE.set(Some(WalkPhase::Isolation));
        let input = held[..base_len].iter().chain(triggers).copied();
        if ScanStop::finish(count_isolation(input, &mut iso_counts, s))?.is_none() {
            return Ok(None);
        }
        #[cfg(test)]
        WALK_PHASE.set(None);
        // Because `held[base_len..]` (`lower`) is derived solely from `held[..base_len]`
        // and `triggers`, a candidate with `iso_counts[X] == 1` appears in no ontology
        // axiom outside its own single pure-union trigger `X ⊑ D1 ⊔ … ⊔ Dk` (or
        // `X ≡ D1 ⊔ … ⊔ Dk`).
    }
    let mut quiet = vec![true; n];
    let mut probed = above.clone();
    let mut zones: Vec<Zone> = Vec::new();
    let mut zone_of_clause = Vec::new();
    let mut isolated_lhs = Vec::new();
    s.reserve(&mut zone_of_clause, heads.len())?;
    s.reserve(&mut isolated_lhs, heads.len())?;
    for (hi, head) in heads.iter().enumerate() {
        if head.counted.is_none()
            && head.exprs.is_empty()
            && head.members.is_empty()
            && head.lhs.len() == 1
            && iso_counts.get(&head.lhs[0]).copied().unwrap_or(0) == 1
            && let Some(nx) = node(&head.lhs[0])
        {
            probed[nx] = true;
            zone_of_clause.push(None);
            s.grow(head.lhs[0].as_str().len())?;
            isolated_lhs.push(Some(head.lhs[0].clone()));
            continue;
        }
        isolated_lhs.push(None);
        zone_of_clause.push(Some(zones.len()));
        // the nodes below a head
        let mut from: Vec<usize> = head.classes.iter().filter_map(node).collect();
        from.extend(head_exist_holders[hi].iter().copied());
        stamp += 1;
        let Some(below) = descendants(&from, &kids, bottom, &mut seen, stamp, s)? else {
            return Ok(None);
        };
        // The nodes that take one successor at most: every node when the definition
        // offers nothing else or a restriction over what it counts has no named
        // holder, and else those below a holder of a slot over the same property whose
        // filler is above what the definition counts.
        let mut all_few = head.few && !head.more;
        let mut holders: Vec<usize> = Vec::new();
        let mut extra_few: Vec<u32> = Vec::new();
        if let (true, true, Some((property, filler))) = (head.few, head.more, &head.counted) {
            let counted = filler.as_ref().and_then(node);
            for slot in &slots.list {
                if !s.spend(1 + slot.holders.len())? {
                    return Ok(None);
                }
                let over = slot.property == *property
                    && match (counted, node(&slot.filler)) {
                        (Some(d), Some(f)) => rows.has(d as u32, f as u32),
                        // a filler that is not a satisfiable named class is not compared
                        _ => true,
                    };
                if !over {
                    continue;
                }
                all_few |= slot.open;
                holders.extend(slot.holders.iter().filter_map(node));
            }
            // Another counted definition with only `few` (`≤1 R.F'`) injects `≤1 R.F'` on
            // every node satisfying its LHS outside its own head; nodes where `F ⊑ F'`
            // cannot also take `more` (`≥(n+1) R.F`), so they must take `few` here too.
            for other in heads {
                let (true, false, Some((other_prop, other_filler))) =
                    (other.few, other.more, &other.counted)
                else {
                    continue;
                };
                if *other_prop != *property {
                    continue;
                }
                let other_counted = other_filler.as_ref().and_then(node);
                let over = match (counted, other_counted) {
                    (Some(d), Some(f)) => rows.has(d as u32, f as u32),
                    _ => true,
                };
                if !over {
                    continue;
                }
                if other.lhs.is_empty() {
                    all_few = true;
                } else {
                    let other_lhs_nodes: Vec<usize> = other.lhs.iter().filter_map(node).collect();
                    if other_lhs_nodes.len() == other.lhs.len() {
                        let other_from: Vec<usize> =
                            other.classes.iter().filter_map(node).collect();
                        stamp += 1;
                        let Some(other_below) =
                            descendants(&other_from, &kids, bottom, &mut seen, stamp, s)?
                        else {
                            return Ok(None);
                        };
                        stamp += 1;
                        let Some(cand) =
                            descendants(&other_lhs_nodes[..1], &kids, bottom, &mut seen, stamp, s)?
                        else {
                            return Ok(None);
                        };
                        for x in cand {
                            if other_below.binary_search(&x).is_err()
                                && other_lhs_nodes[1..].iter().all(|&m| rows.has(x, m as u32))
                            {
                                s.push(&mut extra_few, x)?;
                            }
                        }
                    }
                }
            }
        }
        let few = if all_few {
            Vec::new()
        } else {
            stamp += 1;
            let Some(mut few) = descendants(&holders, &kids, bottom, &mut seen, stamp, s)? else {
                return Ok(None);
            };
            if !extra_few.is_empty() {
                for x in extra_few {
                    s.push(&mut few, x)?;
                }
                sort(&mut few, s.limits)?;
                few.dedup();
            }
            few
        };
        // For a guarded enumeration `L ⊑ {i1, ..., ik}`, the named individuals `i1, ..., ik`
        // already satisfy the inclusion and take no guard, while every class that the lower
        // bound gives to any of them is left open so that those individuals do not inherit
        // the guard through a class axiom.
        let mut below_inds: Vec<usize> = Vec::new();
        let mut open: Vec<u32> = Vec::new();
        if head.counted.is_none() && head.members.is_empty() {
            s.reserve(&mut open, ranges.len())?;
            for chunk in ranges.chunks(RANGE_POLL_STEP) {
                if !s.spend(chunk.len())? {
                    return Ok(None);
                }
                open.extend_from_slice(chunk);
            }
        }
        for member in &head.members {
            if let Ok(idx) = individuals.binary_search_by(|n| n.as_str().cmp(member.as_str())) {
                s.push(&mut below_inds, idx)?;
                let key = idx as u64;
                let from = types.partition_point(|&p| p >> 32 < key);
                let to = types.partition_point(|&p| p >> 32 <= key);
                if !s.spend(1 + (to - from))? {
                    return Ok(None);
                }
                for &p in &types[from..to] {
                    let x = (p & u32::MAX as u64) as usize;
                    if x != bottom {
                        if !s.spend(1 + rows.above[x].len())? {
                            return Ok(None);
                        }
                        for m in up(x) {
                            s.push(&mut open, m as u32)?;
                        }
                    }
                }
            }
        }
        below_inds.sort_unstable();
        below_inds.dedup();
        // A class above a node below a head, or above one that takes the other guard,
        // takes no guard by an axiom.
        for &x in &below {
            if !s.spend(1 + rows.above[x as usize].len())? {
                return Ok(None);
            }
            for m in up(x as usize) {
                s.push(&mut open, m as u32)?;
            }
        }
        for &x in &few {
            if !s.spend(1 + rows.above[x as usize].len())? {
                return Ok(None);
            }
            for &m in rows.above[x as usize].iter() {
                if few.binary_search(&m).is_err() {
                    s.push(&mut open, m)?;
                }
            }
        }
        sort(&mut open, s.limits)?;
        for &x in below.iter().chain(&few) {
            if !s.spend(1)? {
                return Ok(None);
            }
            quiet[x as usize] = false;
        }
        // Compact in place so the marking and lookup poll even on a wide row.
        let mut kept = 0;
        for i in 0..open.len() {
            if !s.spend(1)? {
                return Ok(None);
            }
            let x = open[i];
            if kept == 0 || open[kept - 1] != x {
                if !s.spend(2)? {
                    return Ok(None);
                }
                quiet[x as usize] = false;
                probed[x as usize] |= below.binary_search(&x).is_err();
                open[kept] = x;
                kept += 1;
            }
        }
        open.truncate(kept);
        s.push(
            &mut zones,
            Zone {
                below,
                below_inds,
                few,
                all_few,
                open,
            },
        )?;
    }
    let mut aligned = vec![false; slot_count * slot_count];
    // The node of each slot's filler and the first slot over its property are read once.
    // The pairs below ask for them a number of times cubic in the slots of one property,
    // and each answer was a search of the taxonomy's names or a comparison of two
    // property expressions.
    let mut slot_scratch = Held::new(s.meter);
    slot_scratch.grow(
        slot_count * (size_of::<Option<u32>>() + size_of::<u32>()),
        s,
    )?;
    let mut fillers: Vec<Option<u32>> = Vec::with_capacity(slot_count);
    let mut leaders: Vec<u32> = Vec::with_capacity(slot_count);
    for (a, slot) in slots.list.iter().enumerate() {
        fillers.push(node(&slot.filler).map(|x| x as u32));
        let leader = (0..a)
            .find(|&b| leaders[b] as usize == b && slots.list[b].property == slot.property)
            .unwrap_or(a);
        leaders.push(leader as u32);
    }
    for a in 0..slot_count {
        for b in 0..slot_count {
            if a == b || leaders[a] != leaders[b] {
                continue;
            }
            if !s.spend(1)? {
                return Ok(None);
            }
            let (Some(x), Some(y)) = (fillers[a], fillers[b]) else {
                continue;
            };
            // the fillers are one above the other, or both below the filler of a third
            // slot over the property, whose two successors are theirs
            aligned[a * slot_count + b] = rows.has(x, y)
                || rows.has(y, x)
                || (0..slot_count).any(|third| {
                    leaders[third] == leaders[a]
                        && fillers[third].is_some_and(|z| rows.has(x, z) && rows.has(y, z))
                });
        }
    }
    drop((fillers, leaders, slot_scratch));
    Ok(Some(Plain {
        passive: Vec::new(),
        recipes: Vec::new(),
        real: Vec::new(),
        tax,
        bottom,
        above,
        zones,
        zone_of_clause,
        isolated_lhs,
        quiet,
        probed,
        aligned,
        extra_parts,
        made_roles,
        names,
    }))
}

/// Checks whether every slot property and all of its sub-properties are forward-only (no
/// inverses, symmetry, reflexivity, role chains into the slot, nominals, keys, or shared
/// non-slot counting). When so, returns the sub-property closure `r_slot_in` so `made()`
/// need only be attached at `r_slot_in` existential/min-cardinality/assertion sites.
fn forward_only_made_roles<'a>(
    slots: &'a Slots,
    held: &[&'a K],
    triggers: &[&'a K],
    s: &Scratch<'_>,
) -> Result<Option<FxHashSet<ObjectPropertyExpression>>, Error> {
    if slots.list.is_empty() {
        return Ok(None);
    }
    // An edge and its inverse mirror have the same direction change.
    // Borrow names throughout both searches. Only the final forward set
    // outlives the graph and needs its own property strings.
    type Role<'a> = (&'a ObjectProperty, bool);
    fn role(p: &ObjectPropertyExpression) -> Role<'_> {
        (
            p.named(),
            matches!(p, ObjectPropertyExpression::InverseOf(_)),
        )
    }
    fn inverse(p: &ObjectPropertyExpression) -> Role<'_> {
        (p.named(), !role(p).1)
    }
    fn forward((p, inv): Role<'_>) -> bool {
        !inv && p.as_str() != crate::vocab::OWL_TOP_OBJECT_PROPERTY
    }
    let mut tmp = Held::new(s.meter);
    let mut sub_edges: FxHashMap<&ObjectProperty, Vec<Role<'_>>> = FxHashMap::default();
    let mut sup_edges: FxHashMap<&ObjectProperty, Vec<Role<'_>>> = FxHashMap::default();
    let mut add_edge = |(sub, a): Role<'a>, (sup, b): Role<'a>| -> Result<(), Error> {
        let subs = tmp.map_entry(&mut sub_edges, sup, s)?;
        tmp.push_vec(subs, (sub, a ^ b), s)?;
        let sups = tmp.map_entry(&mut sup_edges, sub, s)?;
        tmp.push_vec(sups, (sup, a ^ b), s)
    };
    for &ax in held.iter().chain(triggers.iter()) {
        if !s.spend(1)? {
            return Ok(None);
        }
        match ax {
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(a), b) => {
                add_edge(role(a), role(b))?;
            }
            K::EquivalentObjectProperties(ps) => {
                let mut members = ps.iter();
                let Some(first) = members.next() else {
                    continue;
                };
                for other in members {
                    if !s.spend(2)? {
                        return Ok(None);
                    }
                    add_edge(role(first), role(other))?;
                    add_edge(role(other), role(first))?;
                }
            }
            K::InverseObjectProperties(a, b) => {
                add_edge(role(a), inverse(b))?;
                add_edge(inverse(b), role(a))?;
            }
            K::SymmetricObjectProperty(p) => add_edge(role(p), inverse(p))?,
            K::HasKey(..) | K::InverseFunctionalObjectProperty(_) => return Ok(None),
            _ => {}
        }
    }
    let mut r_slot_in = FxHashSet::default();
    let mut stack = Vec::new();
    for slot in &slots.list {
        let p = role(&slot.property);
        if !s.spend(1)? || !forward(p) {
            return Ok(None);
        }
        if tmp.insert_set(&mut r_slot_in, p, s)? {
            tmp.push_vec(&mut stack, p, s)?;
        }
    }
    while let Some((p, inv)) = stack.pop() {
        #[cfg(test)]
        WALK_PHASE.set((!sub_edges.contains_key(p)).then_some(WalkPhase::SubLeaves));
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        if let Some(subs) = sub_edges.get(p) {
            for &(name, flip) in subs {
                let q = (name, inv ^ flip);
                if !s.spend(1)? || !forward(q) {
                    return Ok(None);
                }
                if tmp.insert_set(&mut r_slot_in, q, s)? {
                    tmp.push_vec(&mut stack, q, s)?;
                }
            }
        }
    }
    #[cfg(test)]
    WALK_PHASE.set(None);
    let mut r_slot_sup = FxHashSet::default();
    for &p in &r_slot_in {
        if !s.spend(1)? {
            return Ok(None);
        }
        tmp.insert_set(&mut r_slot_sup, p, s)?;
        tmp.push_vec(&mut stack, p, s)?;
    }
    while let Some((p, inv)) = stack.pop() {
        #[cfg(test)]
        WALK_PHASE.set((!sup_edges.contains_key(p)).then_some(WalkPhase::SupLeaves));
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        if let Some(sups) = sup_edges.get(p) {
            for &(name, flip) in sups {
                let q = (name, inv ^ flip);
                if !s.spend(1)? {
                    return Ok(None);
                }
                if tmp.insert_set(&mut r_slot_sup, q, s)? {
                    tmp.push_vec(&mut stack, q, s)?;
                }
            }
        }
    }
    #[cfg(test)]
    WALK_PHASE.set(None);
    let check_expr = |root: &C, init_pos: bool| -> Result<bool, Error> {
        let mut hold = Held::new(s.meter);
        let mut st = Vec::new();
        hold.push_vec(&mut st, (root, init_pos), s)?;
        let mut steps = 0usize;
        while let Some((e, pos)) = st.pop() {
            steps += 1;
            if steps > EXPR_NODES || !s.spend(1)? {
                return Ok(false);
            }
            match e {
                C::ObjectOneOf(_) | C::ObjectHasValue(..) => return Ok(false),
                C::ObjectHasSelf(p) => {
                    if r_slot_in.contains(&role(p)) || r_slot_in.contains(&inverse(p)) {
                        return Ok(false);
                    }
                }
                C::ObjectSomeValuesFrom(p, f) => {
                    if pos && r_slot_sup.contains(&inverse(p)) {
                        return Ok(false);
                    }
                    hold.push_vec(&mut st, (f, pos), s)?;
                }
                C::ObjectAllValuesFrom(_, f) => {
                    hold.push_vec(&mut st, (f, pos), s)?;
                }
                C::ObjectMinCardinality(_, p, f) => {
                    if pos && r_slot_sup.contains(&inverse(p)) {
                        return Ok(false);
                    }
                    if let Some(f) = f {
                        hold.push_vec(&mut st, (f, pos), s)?;
                    }
                }
                C::ObjectMaxCardinality(_, p, f) => {
                    if pos {
                        if r_slot_sup.contains(&inverse(p)) {
                            return Ok(false);
                        }
                        if r_slot_sup.contains(&role(p)) && slots.of(p, f).is_none() {
                            return Ok(false);
                        }
                    }
                    if let Some(f) = f {
                        hold.push_vec(&mut st, (f, !pos), s)?;
                    }
                }
                C::ObjectExactCardinality(_, p, f) => {
                    if r_slot_sup.contains(&inverse(p)) {
                        return Ok(false);
                    }
                    if r_slot_sup.contains(&role(p)) && slots.of(p, f).is_none() {
                        return Ok(false);
                    }
                    if let Some(f) = f {
                        hold.push_vec(&mut st, (f, true), s)?;
                        hold.push_vec(&mut st, (f, false), s)?;
                    }
                }
                C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                    for c in cs {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        hold.push_vec(&mut st, (c, pos), s)?;
                    }
                }
                C::ObjectComplementOf(c) => hold.push_vec(&mut st, (c, !pos), s)?,
                _ => {}
            }
        }
        Ok(true)
    };
    for &ax in held.iter().chain(triggers.iter()) {
        if !s.spend(1)? {
            return Ok(None);
        }
        match ax {
            K::InverseObjectProperties(a, b) => {
                if r_slot_sup.contains(&role(a))
                    || r_slot_sup.contains(&role(b))
                    || r_slot_sup.contains(&inverse(a))
                    || r_slot_sup.contains(&inverse(b))
                {
                    return Ok(None);
                }
            }
            K::SymmetricObjectProperty(p) | K::FunctionalObjectProperty(p) => {
                if r_slot_sup.contains(&role(p)) || r_slot_sup.contains(&inverse(p)) {
                    return Ok(None);
                }
            }
            K::ReflexiveObjectProperty(p) | K::TransitiveObjectProperty(p) => {
                if r_slot_in.contains(&role(p)) || r_slot_in.contains(&inverse(p)) {
                    return Ok(None);
                }
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(_), t) => {
                if r_slot_in.contains(&role(t)) || r_slot_in.contains(&inverse(t)) {
                    return Ok(None);
                }
            }
            K::SubClassOf(a, b) => {
                if !check_expr(a, false)? || !check_expr(b, true)? {
                    return Ok(None);
                }
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    if !check_expr(c, true)? || !check_expr(c, false)? {
                        return Ok(None);
                    }
                }
            }
            K::DisjointClasses(cs) => {
                for c in cs {
                    if !check_expr(c, false)? {
                        return Ok(None);
                    }
                }
            }
            K::DisjointUnion(_, cs) => {
                for c in cs {
                    if !check_expr(c, true)? || !check_expr(c, false)? {
                        return Ok(None);
                    }
                }
            }
            K::ClassAssertion(c, _)
            | K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c) => {
                if !check_expr(c, true)? {
                    return Ok(None);
                }
            }
            K::ObjectPropertyAssertion(p, _, _) => {
                let p_inv = inverse(p);
                if r_slot_in.contains(&role(p))
                    || r_slot_in.contains(&p_inv)
                    || r_slot_sup.contains(&p_inv)
                {
                    return Ok(None);
                }
            }
            _ => {}
        }
    }
    let mut roles = FxHashSet::default();
    let mut output = Held::new(s.meter);
    for (p, _) in r_slot_in {
        if !s.spend(1)? {
            return Ok(None);
        }
        output.grow(p.as_str().len(), s)?;
        output.insert_set(&mut roles, ObjectPropertyExpression::Property(p.clone()), s)?;
    }
    output.bytes = 0;
    Ok(Some(roles))
}

/// The axioms of a split bound.
pub(super) struct Marked<'a> {
    /// the caller's axioms that the bound keeps as they are
    pub(super) kept: Vec<&'a K>,
    pub(super) owned: Vec<K>,
}

/// The input-dependent part of marking. A cached split reuses the rest
/// and calls this only for the axioms changed by the current pick.
pub(super) fn marked_inputs<'a>(
    base: &[&'a K],
    picked: &'a [K],
    slots: &Slots,
    plain: &Plain<'_>,
    root_alt: Option<&RootAlt>,
    s: &Scratch<'_>,
) -> Result<Option<Marked<'a>>, Error> {
    let mark = s.meter.mark();
    let result = marked_inputs_inner(base, picked, slots, plain, root_alt, None, s);
    if !matches!(result, Ok(Some(_))) {
        s.meter.settle(mark, 0, 0);
    }
    result
}

fn marked_inputs_inner<'a>(
    base: &[&'a K],
    picked: &'a [K],
    slots: &Slots,
    plain: &Plain<'_>,
    root_alt: Option<&RootAlt>,
    mut witnesses: Option<(std::ops::Range<usize>, Marked<'a>)>,
    s: &Scratch<'_>,
) -> Result<Option<Marked<'a>>, Error> {
    let mut scan = super::TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    let mut kept: Vec<&'a K> = Vec::new();
    let mut owned: Vec<K> = Vec::new();
    let ax_needs_mark = |ax: &K, left: &mut usize| -> Option<bool> {
        match ax {
            K::Declaration(_)
            | K::SubObjectPropertyOf(..)
            | K::EquivalentObjectProperties(_)
            | K::DisjointObjectProperties(_)
            | K::InverseObjectProperties(..)
            | K::FunctionalObjectProperty(_)
            | K::InverseFunctionalObjectProperty(_)
            | K::ReflexiveObjectProperty(_)
            | K::IrreflexiveObjectProperty(_)
            | K::SymmetricObjectProperty(_)
            | K::AsymmetricObjectProperty(_)
            | K::TransitiveObjectProperty(_)
            | K::SubDataPropertyOf(..)
            | K::EquivalentDataProperties(_)
            | K::DisjointDataProperties(_)
            | K::FunctionalDataProperty(_)
            | K::ObjectPropertyAssertion(..)
            | K::NegativeObjectPropertyAssertion(..)
            | K::DataPropertyAssertion(..)
            | K::NegativeDataPropertyAssertion(..)
            | K::SameIndividual(_)
            | K::DifferentIndividuals(_)
            | K::DatatypeDefinition(..) => Some(false),
            K::ClassAssertion(c, _)
            | K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c) => {
                Walk::expr_needs_mark(c, true, slots, plain, root_alt, None, left)
            }
            K::SubClassOf(l, r) => {
                let holder = match l {
                    C::Class(hc) if !plain.extra_parts.is_empty() => plain.node(hc),
                    _ => None,
                };
                let a = Walk::expr_needs_mark(l, false, slots, plain, root_alt, None, left)?;
                let b = Walk::expr_needs_mark(r, true, slots, plain, root_alt, holder, left)?;
                Some(a || b)
            }
            K::EquivalentClasses(_) => {
                let mut any = false;
                for (l, r) in inclusions(ax)? {
                    let holder = match l {
                        C::Class(hc) if !plain.extra_parts.is_empty() => plain.node(hc),
                        _ => None,
                    };
                    any |= Walk::expr_needs_mark(l, false, slots, plain, root_alt, None, left)?;
                    any |= Walk::expr_needs_mark(r, true, slots, plain, root_alt, holder, left)?;
                }
                Some(any)
            }
            K::DisjointClasses(cs) => {
                let mut any = false;
                for c in cs.iter() {
                    any |= Walk::expr_needs_mark(c, false, slots, plain, root_alt, None, left)?;
                }
                Some(any)
            }
            K::DisjointUnion(_, cs) => {
                let mut any = false;
                for c in cs.iter() {
                    any |= Walk::expr_needs_mark(c, true, slots, plain, root_alt, None, left)?;
                    any |= Walk::expr_needs_mark(c, false, slots, plain, root_alt, None, left)?;
                }
                Some(any)
            }
            K::HasKey(c, ..) => Walk::expr_needs_mark(c, false, slots, plain, root_alt, None, left),
            _ => Some(true),
        }
    };
    let mut input = base.iter().copied().chain(picked.iter()).enumerate();
    while let Some((i, ax)) = input.next() {
        scan.step()?;
        if witnesses
            .as_ref()
            .is_some_and(|(range, _)| i == range.start)
        {
            let (range, rows) = witnesses.take().unwrap();
            let buffers = vec_bytes(&rows.kept) + vec_bytes(&rows.owned);
            for _ in 1..range.len() {
                scan.step()?;
                input.next();
            }
            for row in rows.kept {
                scan.step()?;
                s.push(&mut kept, row)?;
            }
            for row in rows.owned {
                scan.step()?;
                s.push(&mut owned, row)?;
            }
            s.meter.free(buffers);
            continue;
        }
        let mut left = EXPR_NODES;
        match ax_needs_mark(ax, &mut left) {
            None => return Ok(None),
            Some(false) => {
                if !s.spend(1 + EXPR_NODES - left)? {
                    return Ok(None);
                }
                s.push(&mut kept, ax)?;
                continue;
            }
            Some(true) => {}
        }
        // Input operands may live in both the temporary rewrite and its
        // collection buffers. A cycle visits each operand twice, a disjoint
        // union also builds the union and repeats its left name.
        let mut tmp = Held::new(s.meter);
        let mut done = Vec::new();
        let input = dl_reduce::axiom_retained_heap_bytes_poll(ax, &mut |_| scan.step())?;
        let (capacity, bytes) = match ax {
            K::EquivalentClasses(cs) => (cs.len(), input.saturating_mul(4)),
            K::DisjointUnion(k, cs) => (
                cs.len().saturating_add(2),
                input
                    .saturating_mul(6)
                    .saturating_add(k.as_str().len().saturating_mul(cs.len()))
                    .saturating_add(dl_reduce::btree_set_bytes::<C>(cs.len()).saturating_mul(2)),
            ),
            _ => (1, input.saturating_mul(2)),
        };
        tmp.grow(bytes, s)?;
        tmp.reserve_vec(&mut done, capacity, s)?;
        let mut stopped = None;
        let mut admit_extra = |bytes| match tmp.grow(bytes, s) {
            Ok(()) => Some(()),
            Err(e) => {
                stopped = Some(e);
                None
            }
        };
        let mut walk = Walk {
            admit_extra: &mut admit_extra,
            slots,
            plain: Some(plain),
            root_alt,
            holder: None,
            left: EXPR_NODES,
            changed: false,
        };
        let read = match ax {
            K::SubClassOf(..) | K::EquivalentClasses(_) => {
                let mut all = Some(());
                if let Some(incls) = inclusions(ax) {
                    for (l, r) in incls {
                        scan.step()?;
                        walk.holder = None;
                        let Some(ml) = walk.mark(l, false) else {
                            all = None;
                            break;
                        };
                        walk.holder = match l {
                            C::Class(hc) if !plain.extra_parts.is_empty() => plain.node(hc),
                            _ => None,
                        };
                        let Some(mr) = walk.mark(r, true) else {
                            all = None;
                            break;
                        };
                        done.push(K::SubClassOf(ml, mr));
                    }
                    walk.holder = None;
                    all
                } else {
                    None
                }
            }
            _ => rewritten(ax, &mut |e, pos| walk.mark(e, pos), &mut done),
        };
        let (left, changed) = (walk.left, walk.changed);
        if let Some(e) = stopped {
            return Err(e);
        }
        if !s.spend(1 + EXPR_NODES - left)? || read.is_none() {
            return Ok(None);
        }
        if !changed {
            s.push(&mut kept, ax)?;
            continue;
        }
        for k in done {
            if !dl::is_horn_polled(&k, &mut || poll(s.limits))? {
                return Ok(None);
            }
            keep(&mut owned, k, s)?;
        }
    }
    if let Some(mr) = &plain.made_roles {
        for ax in base.iter().copied().chain(picked.iter()) {
            scan.step()?;
            if let K::ObjectPropertyAssertion(p, _, obj) = ax
                && mr.contains(p)
            {
                let mut tmp = Held::new(s.meter);
                tmp.grow(
                    MARK_BYTES.saturating_add(dl_reduce::ind_retained_bytes(obj)),
                    s,
                )?;
                keep(&mut owned, K::ClassAssertion(made(), obj.clone()), s)?;
            }
        }
    }
    Ok(Some(Marked { kept, owned }))
}

fn eff_stated(root_alt: Option<&RootAlt>, z: usize, zone: &Zone, y: usize) -> Option<bool> {
    if root_alt.is_some_and(|ra| ra.open_ancestors[y] && ra.alt_zones[z]) {
        None
    } else {
        zone.stated(y)
    }
}

/// The eager bound and the bottom cursor use exactly the same node clauses.
/// In particular inheritance always sees the full taxonomy, even if the parent
/// has not been reached by the cursor.
pub(super) struct Groups<'a, 'm> {
    plain: &'a Plain<'a>,
    alt: Option<&'a RootAlt>,
    affected: Option<&'a [bool]>,
    has_real_class: std::borrow::Cow<'a, [bool]>,
    marks: Vec<C>,
    fill_marks: Vec<C>,
    stated: Vec<C>,
    _held: Held<'m>,
}

impl<'a, 'm> Groups<'a, 'm> {
    pub(super) fn new(
        plain: &'a Plain<'a>,
        alt: Option<&'a RootAlt>,
        affected: Option<&'a [bool]>,
        s: &Scratch<'m>,
    ) -> Result<Self, ScanStop> {
        let mut held = Held::new(s.meter);
        let has_real_class = if plain.real.is_empty() {
            let mut has_real_class = Vec::new();
            held.reserve_vec(&mut has_real_class, plain.tax.nodes().len(), s)?;
            for (x, node) in plain.tax.nodes().iter().enumerate() {
                s.scan_step()?;
                let mut real = false;
                if x != plain.bottom && !plain.passive(x) {
                    for c in &node.classes {
                        s.scan_step()?;
                        if !guarded::ours(c.as_str()) && c.as_str() != crate::vocab::OWL_THING {
                            real = true;
                            break;
                        }
                    }
                }
                has_real_class.push(real);
            }
            std::borrow::Cow::Owned(has_real_class)
        } else {
            std::borrow::Cow::Borrowed(plain.real.as_slice())
        };
        let mut marks = Vec::new();
        let mut fill_marks = Vec::new();
        let mut stated = Vec::new();
        let count = plain.zones.len();
        // Each zone contributes at most one guard or span per list.
        let n = count.saturating_add(2);
        for v in [&mut marks, &mut fill_marks, &mut stated] {
            held.reserve_vec(v, n, s)?;
        }
        held.grow(n.saturating_mul(3 * MARK_BYTES + 1), s)?;
        let mut active = false;
        if let Some(ra) = alt {
            for &zone in &ra.alt_zones {
                s.scan_step()?;
                active |= zone;
            }
        }
        Ok(Self {
            plain,
            alt: alt.filter(|_| active),
            affected,
            has_real_class,
            marks,
            fill_marks,
            stated,
            _held: held,
        })
    }

    pub(super) fn node(&self, iri: &str) -> Option<usize> {
        let name = match iri.strip_prefix(guarded::OURS) {
            Some("p0") => crate::vocab::OWL_THING,
            Some(rest) => rest
                .strip_prefix("c:")
                .or_else(|| rest.strip_prefix("fp:"))?,
            None => iri,
        };
        self.plain.tax.node_of_iri(name)
    }

    pub(super) fn emit(
        &mut self,
        x: usize,
        owned: &mut Vec<K>,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        let plain = self.plain;
        if x == plain.bottom {
            return Ok(true);
        }
        let node = &plain.tax.nodes()[x];
        if !s.spend_with_poll_interval(node.parents.len().saturating_mul(2), 32)? {
            return Ok(false);
        }
        let root_alt = self
            .alt
            .filter(|_| self.affected.is_none_or(|mask| mask[x]));
        let count = plain.zones.len();
        let has_real_class = &self.has_real_class;
        let (marks, fill_marks, stated) = (&mut self.marks, &mut self.fill_marks, &mut self.stated);
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(false);
        }
        if plain.passive(x) {
            let k = &node.classes[0];
            let _tmp = probe_scratch(k.as_str(), false, s)?;
            let root = probe(k);
            if !probe_below(owned, &root, &[], &C::Class(k.clone()), s)? {
                return Ok(false);
            }
            for mark in &plain.all() {
                if !probe_below(owned, &root, &[], mark, s)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        marks.clear();
        fill_marks.clear();
        stated.clear();
        let open_anc = root_alt.is_some_and(|ra| ra.open_ancestors[x]);
        let is_open = root_alt.is_some_and(|ra| ra.open_nodes[x]);
        if open_anc {
            if !s.spend(count * 2)? {
                return Ok(false);
            }
            if plain.above[x] {
                fill_marks.push(made());
            }
            plain.guards_indexed(&|_, zone| zone.needs(x), fill_marks);
            if is_open {
                let ra = root_alt.unwrap();
                if plain.above[x] {
                    marks.push(made());
                }
                let mut wants = vec![false; count];
                for (z, zone) in plain.zones.iter().enumerate() {
                    if !s.spend_with_poll_interval(1, 32)? {
                        return Ok(false);
                    }
                    if let Some(few) = zone.needs(x) {
                        if ra.alt_zones[z] && !few {
                            marks.push(root_guard(z));
                        } else if few == zone.all_few {
                            wants[z] = true;
                        } else {
                            marks.push(guard(z, few));
                        }
                    }
                }
                spans(0, count, &wants, marks);
            }
        } else if plain.probed[x] {
            if !s.spend(count)? {
                return Ok(false);
            }
            plain.marks(x, marks);
        }
        let mut scan = TerminologyScan {
            limits: s.limits,
            steps: 0,
        };
        let mut needs_made = false;
        let recipe = plain.recipes.get(x);
        if let Some(r) = recipe {
            needs_made = r.made;
        } else if plain.made_roles.is_none() && !plain.above[x] {
            if !s.spend(node.parents.len())? {
                return Ok(false);
            }
            let mut inherited = false;
            for &p in &node.parents {
                scan.step()?;
                if has_real_class[p] && !plain.above[p] {
                    inherited = true;
                    break;
                }
            }
            if !inherited {
                needs_made = true;
            }
        }
        let mut needs_full_span = false;
        if let Some(r) = recipe
            && root_alt.is_none()
            && plain.quiet[x]
        {
            needs_full_span = r.full_span;
        } else if count > 0 && plain.quiet[x] && !open_anc {
            if !s.spend(node.parents.len())? {
                return Ok(false);
            }
            let mut inherited = false;
            for &p in &node.parents {
                scan.step()?;
                if has_real_class[p]
                    && plain.quiet[p]
                    && !root_alt.is_some_and(|ra| ra.open_ancestors[p])
                {
                    inherited = true;
                    break;
                }
            }
            if !inherited {
                needs_full_span = true;
            }
        } else if let Some(r) = recipe
            && root_alt.is_none()
            && count <= Guards::WIDTH
        {
            r.stated.emit(&plain.zones, stated);
        } else if count > 0 {
            // Admit the whole scan once, then poll across both loops even if
            // a single zone has a very long list of parents to examine.
            if !s.spend(count.saturating_mul(node.parents.len().saturating_add(1)))? {
                return Ok(false);
            }
            let mut wants = vec![false; count];
            'zones: for (z, zone) in plain.zones.iter().enumerate() {
                scan.step()?;
                let Some(want) = eff_stated(root_alt, z, zone, x) else {
                    continue;
                };
                for &p in &node.parents {
                    scan.step()?;
                    if has_real_class[p] && eff_stated(root_alt, z, zone, p) == Some(want) {
                        continue 'zones;
                    }
                }
                if want == zone.all_few {
                    wants[z] = true;
                } else {
                    stated.push(guard(z, want));
                }
            }
            spans(0, count, &wants, stated);
        }
        if needs_made && needs_full_span {
            stated.push(all_marks());
        } else {
            if needs_made {
                stated.push(made());
            }
            if needs_full_span {
                stated.push(span(0, count));
            }
        }
        for class in &node.classes {
            if !s.spend_with_poll_interval(1, 32)? {
                return Ok(false);
            }
            if guarded::ours(class.as_str())
                || class.as_str() == crate::vocab::OWL_THING
                || (!open_anc && !plain.probed[x] && stated.is_empty())
            {
                continue;
            }
            let _tmp = probe_scratch(class.as_str(), open_anc, s)?;
            let this = C::Class(class.clone());
            let mut emit =
                |sub: &C, operands: &[C], sup: &C| probe_below(owned, sub, operands, sup, s);
            for mark in stated.iter() {
                if !emit(&this, &[], mark)? {
                    return Ok(false);
                }
            }
            if open_anc {
                let fp = fill_probe(class);
                if !fill_marks.is_empty() && !emit(&this, fill_marks, &fp)? {
                    return Ok(false);
                }
                if !emit(&fp, &[], &this)? {
                    return Ok(false);
                }
                for mark in fill_marks.iter() {
                    if !emit(&fp, &[], mark)? {
                        return Ok(false);
                    }
                }
                if !is_open {
                    if !emit(&probe(class), &[], &fp)? {
                        return Ok(false);
                    }
                    continue;
                }
            }
            if open_anc || plain.probed[x] {
                let p = probe(class);
                // Only default marks can name a recursive witness. Alternate
                // probes constrain roots and must not be inherited by fillers.
                if !open_anc && !marks.is_empty() && !emit(&this, marks, &p)? {
                    return Ok(false);
                }
                if !emit(&p, &[], &this)? {
                    return Ok(false);
                }
                for mark in marks.iter() {
                    if !emit(&p, &[], mark)? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
}

/// The first class-only pick fixes an upper bound on all future open
/// ancestors. A root alternate can change a filler only if the input
/// mentions such a class, and a class mark only at such a node or one
/// of its children (which can lose an inherited mark). Partition before
/// marking so the locality index never contains a superseded axiom.
pub(super) struct LocalBase<'a> {
    pub(super) fixed: Marked<'a>,
    variable: Vec<&'a K>,
    ancestors: Vec<bool>,
    pub(super) affected: Vec<bool>,
}

impl<'a> LocalBase<'a> {
    pub(super) fn build(
        base: &[&'a K],
        slots: &Slots,
        plain: &Plain<'_>,
        cap: &Cap,
        rows: &Closure,
        s: &Scratch<'_>,
    ) -> Result<Option<Self>, Error> {
        let n = plain.tax.nodes().len();
        let mut scan = TerminologyScan {
            limits: s.limits,
            steps: 0,
        };
        s.grow(n.saturating_mul(2))?;
        let mut ancestors = vec![false; n];
        for (x, slot) in cap.extras.iter().enumerate() {
            scan.step()?;
            if x != rows.top as usize
                && x != rows.bottom as usize
                && slot.as_ref().is_none_or(|v| !v.is_empty())
            {
                ancestors[x] = true;
                for &p in rows.above[x].iter() {
                    scan.step()?;
                    ancestors[p as usize] = true;
                }
            }
        }
        let mut affected = ancestors.clone();
        for (x, node) in plain.tax.nodes().iter().enumerate() {
            scan.step()?;
            for &p in &node.parents {
                scan.step()?;
                affected[x] |= ancestors[p];
            }
        }
        let top_ancestor = plain.node(&Class::thing()).is_some_and(|x| ancestors[x]);
        let mut fixed = Vec::new();
        let mut temporary = Held::new(s.meter);
        let mut variable = Vec::new();
        for &ax in base {
            scan.step()?;
            // Only the terminology of the marked bound is queried. The
            // individual pass emits assertions exclusively. Keep enumeration
            // rows until after marking, which can split equivalences.
            if assertion(ax) {
                continue;
            }
            let mut changes = false;
            if !matches!(ax, K::Declaration(_)) {
                visit_axiom_entities(ax, &mut |e| {
                    scan.step()?;
                    if let EntityRef::Class(c) = e {
                        changes |= plain.node_of(c).is_some_and(|x| ancestors[x]);
                    }
                    Ok::<(), Error>(())
                })?;
                if !changes && top_ancestor && axiom_has_unqualified_card(ax, &mut scan)? {
                    changes = true;
                }
            }
            if changes {
                s.push(&mut variable, ax)?;
            } else {
                temporary.push_vec(&mut fixed, ax, s)?;
            }
        }
        let Some(fixed) = marked_part(
            &fixed,
            &[],
            slots,
            plain,
            None,
            &[],
            &[],
            &[],
            Some(false),
            s,
        )?
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            fixed,
            variable,
            ancestors,
            affected,
        }))
    }

    pub(super) fn delta<'b>(
        &'b self,
        picked: &'b [K],
        slots: &Slots,
        plain: &Plain<'_>,
        alt: Option<&RootAlt>,
        s: &Scratch<'_>,
    ) -> Result<Option<Marked<'b>>, Error> {
        if let Some(ra) = alt {
            let mut scan = TerminologyScan {
                limits: s.limits,
                steps: 0,
            };
            for (i, &active) in ra.open_ancestors.iter().enumerate() {
                scan.step()?;
                if active && !self.ancestors[i] {
                    return Ok(None);
                }
            }
        }
        marked_part(
            &self.variable,
            picked,
            slots,
            plain,
            alt,
            &[],
            &[],
            &[],
            Some(true),
            s,
        )
    }
}

/// Marks the axioms of a bound, `base` and the strengthened axioms `picked`, and adds
/// the axioms of the slots and the guards, the marks of the classes, the probes and the
/// marks of the individuals, whose types in the lower bound are `types`, pairs of an
/// individual and a node. `None` when the bound does not take an axiom, when a marked
/// axiom is not Horn and past the call's bounds.
#[allow(clippy::too_many_arguments)]
pub(super) fn marked<'a>(
    base: &[&'a K],
    picked: &'a [K],
    slots: &Slots,
    plain: &Plain<'_>,
    root_alt: Option<&RootAlt>,
    individuals: &[&NamedIndividual],
    types: &[u64],
    nameless: &[&Individual],
    s: &Scratch<'_>,
) -> Result<Option<Marked<'a>>, Error> {
    marked_part(
        base,
        picked,
        slots,
        plain,
        root_alt,
        individuals,
        types,
        nameless,
        None,
        s,
    )
}

#[allow(clippy::too_many_arguments)]
fn marked_part<'a>(
    base: &[&'a K],
    picked: &'a [K],
    slots: &Slots,
    plain: &Plain<'_>,
    root_alt: Option<&RootAlt>,
    individuals: &[&NamedIndividual],
    types: &[u64],
    nameless: &[&Individual],
    part_nodes: Option<bool>,
    s: &Scratch<'_>,
) -> Result<Option<Marked<'a>>, Error> {
    let mark = s.meter.mark();
    let result = marked_part_inner(
        base,
        picked,
        slots,
        plain,
        root_alt,
        individuals,
        types,
        nameless,
        part_nodes,
        None,
        s,
    );
    if !matches!(result, Ok(Some(_))) {
        s.meter.settle(mark, 0, 0);
    }
    result
}

#[allow(clippy::too_many_arguments)]
pub(super) fn marked_bound<'a>(
    base: &[&'a K],
    picked: &'a [K],
    slots: &Slots,
    plain: &Plain<'_>,
    root_alt: Option<&RootAlt>,
    individuals: &[&NamedIndividual],
    types: &[u64],
    nameless: &[&Individual],
    templates: Option<&'a private_abox::Templates<'_>>,
    storage: &'a mut private_abox::Assertions,
    s: &Scratch<'_>,
) -> Result<Option<Marked<'a>>, Error> {
    let Some(w) = templates else {
        return marked(
            base,
            picked,
            slots,
            plain,
            root_alt,
            individuals,
            types,
            nameless,
            s,
        );
    };
    let mark = s.meter.mark();
    let result = marked_part_inner(
        base,
        picked,
        slots,
        plain,
        root_alt,
        individuals,
        types,
        nameless,
        None,
        Some((w, storage)),
        s,
    );
    if !matches!(result, Ok(Some(_))) {
        s.meter.settle(mark, 0, 0);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn marked_part_inner<'a>(
    base: &[&'a K],
    picked: &'a [K],
    slots: &Slots,
    plain: &Plain<'_>,
    root_alt: Option<&RootAlt>,
    individuals: &[&NamedIndividual],
    types: &[u64],
    nameless: &[&Individual],
    part_nodes: Option<bool>,
    templates: Option<(
        &'a private_abox::Templates<'_>,
        &'a mut private_abox::Assertions,
    )>,
    s: &Scratch<'_>,
) -> Result<Option<Marked<'a>>, Error> {
    let root_alt = root_alt.filter(|ra| ra.alt_zones.iter().any(|&b| b));
    let witnesses = if let Some((w, storage)) = templates {
        let Some(rows) = w.expand(storage, slots, plain, root_alt, s)? else {
            return Ok(None);
        };
        Some((w.start..w.start + w.len(), rows))
    } else {
        None
    };
    let Some(Marked { kept, mut owned }) =
        marked_inputs_inner(base, picked, slots, plain, root_alt, witnesses, s)?
    else {
        return Ok(None);
    };
    let count = plain.zones.len();
    if part_nodes != Some(true) {
        let n = slots.list.len();
        for (a, slot) in slots.list.iter().enumerate() {
            // Build one inclusion at a time. Hold its cloned filler,
            // intersection and both generated names until keep charges
            // the resulting axiom. No second filler is needed.
            let mut tmp = Held::new(s.meter);
            tmp.grow(slot.filler.as_str().len(), s)?;
            tmp.grow(dl_reduce::btree_set_bytes::<C>(2) + 2 * MARK_BYTES, s)?;
            below(&mut owned, and([slots.filler(a), made()]), part(a, 1), s)?;
            if n > 1 {
                below(&mut owned, and([slots.filler(a), first(a)]), part(a, 1), s)?;
            }
            // a later witness of another slot takes the part of its number in this slot
            // when the two are aligned, and the first part otherwise
            for (b, other) in slots.list.iter().enumerate() {
                if a == b {
                    continue;
                }
                if !s.spend(1 + other.parts as usize)? {
                    return Ok(None);
                }
                if plain.aligned[b * n + a] {
                    for k in 2..=other.parts {
                        below(
                            &mut owned,
                            and([slots.filler(a), part(b, k)]),
                            part(a, k.min(slot.parts)),
                            s,
                        )?;
                    }
                } else {
                    below(&mut owned, rest(b), first(a), s)?;
                }
            }
            tmp.grow((slot.parts as usize) * (MARK_BYTES + size_of::<C>()), s)?;
            let mut parts: Vec<C> = (1..=slot.parts).map(|k| part(a, k)).collect();
            parts.sort();
            keep(
                &mut owned,
                K::DisjointClasses(Multiset::from_sorted_vec(parts)),
                s,
            )?;
        }
        if count > 0 && plain.made_roles.is_none() {
            let mut tmp = Held::new(s.meter);
            tmp.grow(2 * MARK_BYTES, s)?;
            below(&mut owned, all_marks(), made(), s)?;
            below(&mut owned, all_marks(), span(0, count), s)?;
        }
        // The probe of `owl:Thing` takes every mark. Each named class that the lower bound
        // leaves satisfiable takes each mark from an axiom, from the lower bound or on a
        // probe.
        {
            let _tmp = probe_scratch(crate::vocab::OWL_THING, false, s)?;
            let top = probe(&Class::thing());
            let top_marks = plain.all();
            if top_marks.is_empty() {
                if !probe_below(&mut owned, &top, &[], &thing(), s)? {
                    return Ok(None);
                }
            } else {
                for mark in &top_marks {
                    if !probe_below(&mut owned, &top, &[], mark, s)? {
                        return Ok(None);
                    }
                }
            }
        }
    }
    if part_nodes.is_some() {
        debug_assert!(individuals.is_empty() && nameless.is_empty());
        return Ok(Some(Marked { kept, owned }));
    }
    let node_count = plain.tax.nodes().len();
    let Some(mut groups) = ScanStop::finish(Groups::new(plain, root_alt, None, s))? else {
        return Ok(None);
    };
    for x in 0..node_count {
        if !groups.emit(x, &mut owned, s)? {
            return Ok(None);
        }
    }
    let has_real_class = &groups.has_real_class;
    let marks = &mut groups.marks;
    // an individual takes a guard of each guarded inclusion unless the lower bound
    // proves it in a head. Precompute sparse per-node zone indices so individuals whose
    // types hit no zone take the full default span in O(types) without per-zone scans.
    {
        let mut zone_held = Held::new(s.meter);
        let mut below_zones: Vec<Vec<u32>> = Vec::new();
        let mut few_zones: Vec<Vec<u32>> = Vec::new();
        let mut enum_ind_zones: FxHashMap<usize, Vec<u32>> = FxHashMap::default();
        let mut ind_below: Vec<u32> = Vec::new();
        let mut ind_few: Vec<u32> = Vec::new();
        let mut wants: Vec<bool> = Vec::new();
        if count > 0 && !individuals.is_empty() {
            zone_held.reserve_vec(&mut below_zones, node_count, s)?;
            zone_held.reserve_vec(&mut few_zones, node_count, s)?;
            zone_held.reserve_vec(&mut ind_below, count, s)?;
            zone_held.reserve_vec(&mut ind_few, count, s)?;
            zone_held.reserve_vec(&mut wants, count, s)?;
            below_zones.resize_with(node_count, Vec::new);
            few_zones.resize_with(node_count, Vec::new);
            ind_below.resize(count, 0u32);
            ind_few.resize(count, 0u32);
            wants.resize(count, false);
            for (c, zone) in plain.zones.iter().enumerate() {
                if !s.spend(1 + zone.below.len() + zone.few.len() + zone.below_inds.len())? {
                    return Ok(None);
                }
                let c = c as u32;
                for &x in &zone.below {
                    zone_held.push_vec(&mut below_zones[x as usize], c, s)?;
                }
                if !zone.all_few {
                    for &x in &zone.few {
                        zone_held.push_vec(&mut few_zones[x as usize], c, s)?;
                    }
                }
                for &ind in &zone.below_inds {
                    let entry = zone_held.map_entry(&mut enum_ind_zones, ind, s)?;
                    zone_held.push_vec(entry, c, s)?;
                }
            }
        }
        let mut ind_stamp = 0u32;
        let mut next = 0;
        for (i, &name) in individuals.iter().enumerate() {
            let from = next;
            while types.get(next).is_some_and(|&p| p >> 32 == i as u64) {
                next += 1;
            }
            let mut has_made = plain.made_roles.is_some();
            let mut has_quiet = false;
            let mut any_special = false;
            let mut special_work = 0usize;
            if count > 0 {
                ind_stamp = ind_stamp.wrapping_add(1);
                if ind_stamp == 0 {
                    ind_below.fill(0);
                    ind_few.fill(0);
                    ind_stamp = 1;
                }
                if let Some(ez) = enum_ind_zones.get(&i) {
                    any_special = true;
                    special_work += ez.len();
                    for &c in ez {
                        ind_below[c as usize] = ind_stamp;
                    }
                }
            }
            for &p in &types[from..next] {
                let x = (p & u32::MAX as u64) as usize;
                if has_real_class[x] {
                    if !plain.above[x] {
                        has_made = true;
                    }
                    if count > 0
                        && plain.quiet[x]
                        && !root_alt.is_some_and(|ra| ra.open_ancestors[x])
                    {
                        has_quiet = true;
                    }
                }
                if count > 0 && root_alt.is_some_and(|ra| ra.open_ancestors[x]) {
                    any_special = true;
                }
                if count > 0 {
                    let bz = &below_zones[x];
                    let fz = &few_zones[x];
                    if !bz.is_empty() || !fz.is_empty() {
                        any_special = true;
                        special_work += bz.len() + fz.len();
                        for &c in bz {
                            ind_below[c as usize] = ind_stamp;
                        }
                        for &c in fz {
                            ind_few[c as usize] = ind_stamp;
                        }
                    }
                }
            }
            if !s.spend(1 + (next - from) + special_work + if any_special { count } else { 0 })? {
                return Ok(None);
            }
            if has_made && (count == 0 || (has_quiet && !any_special)) {
                continue;
            }
            let mut tmp = Held::new(s.meter);
            tmp.grow(
                name.as_str()
                    .len()
                    .saturating_mul(2)
                    .saturating_add(MARK_BYTES),
                s,
            )?;
            let name = Individual::Named(name.clone());
            if count == 0 {
                keep(&mut owned, K::ClassAssertion(made(), name), s)?;
                continue;
            }
            if !any_special {
                match (has_made, has_quiet) {
                    (false, false) => {
                        keep(&mut owned, K::ClassAssertion(all_marks(), name), s)?;
                    }
                    (false, true) => {
                        keep(&mut owned, K::ClassAssertion(made(), name), s)?;
                    }
                    (true, false) => {
                        keep(&mut owned, K::ClassAssertion(span(0, count), name), s)?;
                    }
                    (true, true) => {}
                }
                continue;
            }
            if !has_made {
                keep(&mut owned, K::ClassAssertion(made(), name.clone()), s)?;
            }
            marks.clear();
            wants.fill(false);
            for (c, zone) in plain.zones.iter().enumerate() {
                if ind_below[c] == ind_stamp {
                    continue;
                }
                let few = zone.all_few || ind_few[c] == ind_stamp;
                if few == zone.all_few && has_quiet {
                    continue;
                }
                let inherited = types[from..next].iter().any(|&p| {
                    let x = (p & u32::MAX as u64) as usize;
                    has_real_class[x] && eff_stated(root_alt, c, zone, x) == Some(few)
                });
                if inherited {
                    continue;
                }
                if few == zone.all_few {
                    wants[c] = true;
                } else {
                    marks.push(guard(c, few));
                }
            }
            spans(0, count, &wants, marks);
            for mark in marks.drain(..) {
                keep(&mut owned, K::ClassAssertion(mark, name.clone()), s)?;
            }
        }
    }
    // an individual without a name stands for some element, which takes every mark
    let mut mark_hold = Held::new(s.meter);
    let all = if nameless.is_empty() {
        Vec::new()
    } else {
        mark_hold.grow(MARK_BYTES + size_of::<C>(), s)?;
        plain.all()
    };
    for &i in nameless {
        if !s.spend(1)? {
            return Ok(None);
        }
        let mut tmp = Held::new(s.meter);
        tmp.grow(
            dl_reduce::ind_retained_bytes(i).saturating_add(MARK_BYTES + size_of::<C>()),
            s,
        )?;
        for mark in &all {
            keep(&mut owned, K::ClassAssertion(mark.clone(), i.clone()), s)?;
        }
    }
    Ok(Some(Marked { kept, owned }))
}

/// The most restrictions that [`counts`] pairs.
const COUNTS: usize = 1 << 12;

/// Adds to the axioms of a lower bound what an at-least and an at-most restriction of
/// one number say together. When `H1 ⊑ ≥n R.A` and `H2 ⊑ ≤n R.F` are stated of named
/// classes and the lower bound proves `A ⊑ F`, an element of both has `n` successors in
/// `A`, which are in `F`, and no other successor in `F`. So every successor in `F` of
/// an element of `H1 ⊓ H2` is in `A`, which is the Horn axiom `F ⊓ ∃R⁻.(H1 ⊓ H2) ⊑ A`
/// and follows from the ontology. `None` past the call's bound on rows.
pub(super) fn counts(
    rows: &[&K],
    mut out: Vec<K>,
    tax: &Taxonomy,
    closed: &Closure,
    s: &Scratch<'_>,
) -> Result<Option<Vec<K>>, Error> {
    // the restrictions stated of a named class: the class, the number, the property and
    // the filler
    type Stated<'a> = (&'a Class, u32, &'a ObjectPropertyExpression, Class);
    let mut least: Vec<Stated<'_>> = Vec::new();
    let mut most: Vec<Stated<'_>> = Vec::new();
    for &ax in rows {
        if !s.spend(1)? {
            return Ok(None);
        }
        let Some(read) = inclusions(ax) else { continue };
        for (l, r) in read {
            let C::Class(holder) = l else { continue };
            let mut stack = vec![r];
            let mut steps = 0;
            while let Some(e) = stack.pop() {
                steps += 1;
                if steps > CONJUNCTS {
                    break;
                }
                match e {
                    C::ObjectIntersectionOf(cs) => stack.extend(cs.iter()),
                    C::ObjectMinCardinality(n, p, f) if *n >= 2 => {
                        if let Some(class) = named(f) {
                            s.push(&mut least, (holder, *n, p, class))?;
                        }
                    }
                    C::ObjectMaxCardinality(n, p, f) if *n >= 2 => {
                        if let Some(class) = named(f) {
                            s.push(&mut most, (holder, *n, p, class))?;
                        }
                    }
                    C::ObjectExactCardinality(n, p, f) if *n >= 2 => {
                        if let Some(class) = named(f) {
                            s.push(&mut least, (holder, *n, p, class.clone()))?;
                            s.push(&mut most, (holder, *n, p, class))?;
                        }
                    }
                    _ => {}
                }
            }
            if least.len() > COUNTS || most.len() > COUNTS {
                return Ok(Some(out));
            }
        }
    }
    let bottom = closed.bottom as usize;
    let node = |k: &Class| tax.node_of(k).filter(|&x| x != bottom);
    // The node of each at-most filler, read once for all the at-least restrictions it
    // is paired with. A refusal of the list's bytes leaves each pair its own search.
    let bytes = most.len() * size_of::<Option<u32>>();
    let most_nodes = if !least.is_empty() && s.meter.grow(bytes) {
        let held = Held::from_bytes(s.meter, bytes);
        let nodes: Vec<Option<u32>> = most
            .iter()
            .map(|(_, _, _, f)| node(f).map(|y| y as u32))
            .collect();
        Some((nodes, held))
    } else {
        None
    };
    for (h1, n, p, a) in &least {
        let Some(x) = node(a) else { continue };
        if a.as_str() == crate::vocab::OWL_THING {
            continue;
        }
        for (j, (h2, m, q, f)) in most.iter().enumerate() {
            if !s.spend(1)? {
                return Ok(None);
            }
            if n != m || p != q || a == f {
                continue;
            }
            let y = match &most_nodes {
                Some((nodes, _)) => nodes[j],
                None => node(f).map(|y| y as u32),
            };
            let above =
                f.as_str() == crate::vocab::OWL_THING || y.is_some_and(|y| closed.has(x as u32, y));
            if !above {
                continue;
            }
            let both = and([C::Class((*h1).clone()), C::Class((*h2).clone())]);
            let k = K::SubClassOf(
                and([
                    C::Class(f.clone()),
                    C::ObjectSomeValuesFrom(p.inverse(), Box::new(both)),
                ]),
                C::Class(a.clone()),
            );
            if dl::is_horn_polled(&k, &mut || poll(s.limits))? {
                keep(&mut out, k, s)?;
            }
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
#[test]
fn guarded_union_admission_stops_before_publishing() {
    let a = C::Class(Class::new("urn:test:A"));
    let b = C::Class(Class::new("urn:test:B"));
    let union = K::DisjointUnion(
        Class::new("urn:test:U"),
        Multiset::from_sorted_vec(vec![a, b]),
    );
    let run = |start: usize, cancel: bool, allow: bool| {
        let limits = Limits {
            cancelled: Some(std::sync::Arc::new(move || cancel)),
            ..Limits::default()
        };
        let gate = |_: usize| allow;
        let meter = Meter::new(Some(&gate));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(start),
        };
        let mut owned = MeteredAxioms::new(&meter);
        let result = guarded_unions(&[&union], &mut owned, &s).map(|out| {
            out.map(|rows| {
                let n = rows.len();
                let bytes = vec_bytes(&rows);
                drop(rows);
                meter.free(bytes);
                n
            })
        });
        drop(owned);
        assert_eq!(meter.live(), 0);
        result
    };
    assert_eq!(run(0, false, true).unwrap(), Some(4));
    assert!(run(ROW_WORK - 1, false, true).unwrap().is_none());
    assert!(matches!(
        run(RANGE_POLL_STEP - 1, true, true),
        Err(Error::Cancelled)
    ));
    assert!(matches!(run(0, false, false), Err(Error::Memory { .. })));
}

fn expr_has_unqualified_card(e: &C, scan: &mut TerminologyScan<'_>) -> Result<bool, Error> {
    scan.step()?;
    match e {
        C::ObjectMinCardinality(_, _, None) | C::ObjectExactCardinality(_, _, None) => Ok(true),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for c in cs {
                if expr_has_unqualified_card(c, scan)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        C::ObjectComplementOf(c) | C::ObjectSomeValuesFrom(_, c) | C::ObjectAllValuesFrom(_, c) => {
            expr_has_unqualified_card(c, scan)
        }
        C::ObjectMinCardinality(_, _, Some(f))
        | C::ObjectMaxCardinality(_, _, Some(f))
        | C::ObjectExactCardinality(_, _, Some(f)) => expr_has_unqualified_card(f, scan),
        _ => Ok(false),
    }
}

fn axiom_has_unqualified_card(ax: &K, scan: &mut TerminologyScan<'_>) -> Result<bool, Error> {
    scan.step()?;
    if let Some(read) = inclusions(ax) {
        for (l, r) in read {
            if expr_has_unqualified_card(l, scan)? || expr_has_unqualified_card(r, scan)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    match ax {
        K::ClassAssertion(c, _)
        | K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c) => expr_has_unqualified_card(c, scan),
        K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
            for c in cs {
                if expr_has_unqualified_card(c, scan)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod leaf_tests {
    use super::super::tests::{class, classify, ontology};
    use super::*;

    fn assert_lazy_superset(
        local: &LocalBase<'_>,
        delta: &Marked<'_>,
        whole: &Marked<'_>,
        groups: &mut Groups<'_, '_>,
        plain: &Plain<'_>,
        s: &Scratch<'_>,
    ) {
        fn given<'b>(part: &'b Marked<'_>) -> Vec<&'b K> {
            part.kept
                .iter()
                .copied()
                .chain(&part.owned)
                .filter(|k| !assertion(k))
                .collect()
        }
        // Refuse the optional group scratch before constructing any
        // clauses. The ordinary eager pass must still be usable afterwards.
        let deny = |_: usize| false;
        let limited = Meter::new(Some(&deny));
        let tight = Scratch {
            meter: &limited,
            limits: s.limits,
            work: Cell::new(0),
        };
        assert!(matches!(
            Groups::new(plain, groups.alt, Some(&local.affected), &tight),
            Err(ScanStop::Caller(Error::Memory { .. }))
        ));
        assert_eq!(limited.live(), 0);
        let fixed = given(&local.fixed);
        let variable = given(delta);
        let all = given(whole);
        let index = bottom::Index::build(&fixed, s).unwrap();
        let top = guarded::probe(crate::vocab::OWL_THING);
        let held = s.meter.mark();
        for c in plain.tax.nodes().iter().flat_map(|node| &node.classes) {
            let probe = guarded::probe(c.as_str());
            let seeds = [c.as_str(), probe.as_str(), top.as_str()];
            let mut lazy = MeteredAxioms::new(s.meter);
            let module =
                bottom::extract(&index, &variable, &seeds, Some(groups), &mut lazy, s).unwrap();
            let eager = crate::transform::bottom_module_iris_refs(&all, &seeds, &|| false, s.meter)
                .unwrap()
                .unwrap();
            let eager = HeldVec::new(s.meter, eager);
            for ax in eager.iter() {
                assert!(module.contains(ax), "missing {ax:?} for {seeds:?}");
            }
        }
        assert_eq!(s.meter.mark(), held);
    }

    #[test]
    fn group_emission_polls_inside_zone_parent_scan() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let body: String = (0..96)
            .map(|i| format!("SubClassOf(:Child :P{i})\n"))
            .collect();
        let axioms = ontology(&body);
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let slots = slots(&refs, &s).unwrap().unwrap();
        let mut plain = plain(
            &slots,
            &[],
            &refs,
            refs.len(),
            &[],
            &tax,
            &rows,
            &[],
            &[],
            &s,
        )
        .unwrap()
        .unwrap();
        let child = tax.node_of(&class("Child")).unwrap();
        let parents = &tax.node(child).parents;
        assert_eq!(parents.len(), 96);
        // Each zone states a default guard for the child and none for its
        // parents. Deciding inheritance requires visiting every parent.
        let mut open: Vec<_> = parents.iter().map(|&p| p as u32).collect();
        open.sort_unstable();
        plain.quiet[child] = false;
        plain.probed[child] = false;
        plain.zones = (0..4)
            .map(|_| Zone {
                below: Vec::new(),
                below_inds: Vec::new(),
                few: Vec::new(),
                all_few: false,
                open: open.clone(),
            })
            .collect();
        let mut groups = Groups::new(&plain, None, None, &s).unwrap();
        let polls = Arc::new(AtomicUsize::new(0));
        let seen = polls.clone();
        let cancel = Limits {
            cancelled: Some(Arc::new(move || seen.fetch_add(1, Ordering::Relaxed) >= 2)),
            ..Limits::default()
        };
        let stop = Scratch {
            meter: &meter,
            limits: &cancel,
            work: Cell::new(0),
        };
        let mut owned = Vec::new();
        let held = meter.mark();
        assert!(matches!(
            groups.emit(child, &mut owned, &stop),
            Err(Error::Cancelled)
        ));
        assert_eq!(polls.load(Ordering::Relaxed), 3);
        assert!(owned.is_empty());
        assert_eq!(meter.mark(), held);
        assert!(groups.emit(child, &mut owned, &s).unwrap());
        assert!(!owned.is_empty());

        // Quiet child with 96 non-quiet parents must also poll during both
        // inheritance scans (made-roles and full-span quiet inheritance).
        plain.quiet[child] = true;
        for &p in parents {
            plain.quiet[p] = false;
            plain.above[p] = true;
        }
        plain.above[child] = true;
        let mut quiet_groups = Groups::new(&plain, None, None, &s).unwrap();
        let quiet_held = meter.mark();
        let quiet_polls = Arc::new(AtomicUsize::new(0));
        let quiet_seen = quiet_polls.clone();
        let quiet_cancel = Limits {
            cancelled: Some(Arc::new(move || {
                quiet_seen.fetch_add(1, Ordering::Relaxed) >= 2
            })),
            ..Limits::default()
        };
        let quiet_stop = Scratch {
            meter: &meter,
            limits: &quiet_cancel,
            work: Cell::new(0),
        };
        owned.clear();
        assert!(matches!(
            quiet_groups.emit(child, &mut owned, &quiet_stop),
            Err(Error::Cancelled)
        ));
        assert_eq!(quiet_polls.load(Ordering::Relaxed), 3);
        assert!(owned.is_empty());
        assert_eq!(meter.mark(), quiet_held);
        assert!(quiet_groups.emit(child, &mut owned, &s).unwrap());
        assert!(!owned.is_empty());

        // Non-above child with 96 above parents exercises the made-roles scan.
        plain.made_roles = None;
        plain.above[child] = false;
        plain.zones.clear();
        let mut made_groups = Groups::new(&plain, None, None, &s).unwrap();
        let made_held = meter.mark();
        let made_polls = Arc::new(AtomicUsize::new(0));
        let made_seen = made_polls.clone();
        let made_cancel = Limits {
            cancelled: Some(Arc::new(move || {
                made_seen.fetch_add(1, Ordering::Relaxed) >= 2
            })),
            ..Limits::default()
        };
        let made_stop = Scratch {
            meter: &meter,
            limits: &made_cancel,
            work: Cell::new(0),
        };
        owned.clear();
        assert!(matches!(
            made_groups.emit(child, &mut owned, &made_stop),
            Err(Error::Cancelled)
        ));
        assert_eq!(made_polls.load(Ordering::Relaxed), 3);
        assert!(owned.is_empty());
        assert_eq!(meter.mark(), made_held);
        assert!(made_groups.emit(child, &mut owned, &s).unwrap());
        assert!(!owned.is_empty());
    }

    #[test]
    fn root_alternate_delta_reconstructs_the_full_marked_terminology() {
        let input = ontology(
            "SubClassOf(:A ObjectUnionOf(:P :Q))
             SubClassOf(:Child :A) SubClassOf(:Sibling :A)
             SubClassOf(:B ObjectSomeValuesFrom(:r :A))
             SubClassOf(:D ObjectSomeValuesFrom(:r :F))
             ClassAssertion(:B :i) Declaration(NamedIndividual(:i))",
        );
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let (base, triggers): (Vec<_>, Vec<_>) = refs
            .into_iter()
            .partition(|ax| dl::is_horn_polled(ax, &mut || Ok::<(), Error>(())).unwrap());
        let slots = slots(&triggers, &s).unwrap().unwrap();
        let heads = heads(&triggers, true, true, &s).unwrap().unwrap();
        let mut plain = plain(
            &slots,
            &heads,
            &base,
            base.len(),
            &triggers,
            &tax,
            &rows,
            &[],
            &[],
            &s,
        )
        .unwrap()
        .unwrap();
        let n = tax.nodes().len();
        let child = tax.node_of(&class("Child")).unwrap();
        let mut cap = Cap::new(n, &s).unwrap();
        cap.extras.fill(Some(Vec::new()));
        cap.extras[child] = None;
        let uncached = marked(&base, &[], &slots, &plain, None, &[], &[], &[], &s)
            .unwrap()
            .unwrap()
            .owned;
        assert!(plain.prepare_groups(&s).unwrap());
        let cached = marked(&base, &[], &slots, &plain, None, &[], &[], &[], &s)
            .unwrap()
            .unwrap()
            .owned;
        assert_eq!(uncached, cached);
        let local = LocalBase::build(&base, &slots, &plain, &cap, &rows, &s)
            .unwrap()
            .unwrap();
        assert!(local.affected[tax.node_of(&class("Sibling")).unwrap()]);
        let mut ra = RootAlt {
            alt_zones: vec![true; plain.zones.len()],
            open_nodes: vec![false; n],
            open_ancestors: local.ancestors.clone(),
        };
        ra.open_nodes[child] = true;
        let collect = |parts: &[&Marked<'_>]| {
            let mut out: Vec<_> = parts
                .iter()
                .flat_map(|p| p.kept.iter().copied().chain(&p.owned))
                .filter(|k| !assertion(k))
                .cloned()
                .collect();
            out.sort();
            out
        };
        for alt in [Some(&ra), None] {
            let whole = marked(&base, &[], &slots, &plain, alt, &[], &[], &[], &s)
                .unwrap()
                .unwrap();
            let delta = local.delta(&[], &slots, &plain, alt, &s).unwrap().unwrap();
            let mut generated = Marked {
                kept: Vec::new(),
                owned: Vec::new(),
            };
            let mut groups = Groups::new(&plain, alt, Some(&local.affected), &s).unwrap();
            for x in 0..n {
                assert!(groups.emit(x, &mut generated.owned, &s).unwrap());
            }
            assert_eq!(
                collect(&[&whole]),
                collect(&[&local.fixed, &delta, &generated])
            );
            assert_lazy_superset(&local, &delta, &whole, &mut groups, &plain, &s);
        }
        ra.open_ancestors[tax.node_of(&class("D")).unwrap()] = true;
        assert!(
            local
                .delta(&[], &slots, &plain, Some(&ra), &s)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn root_alternate_delta_reconstructs_unqualified_cardinality_witnesses() {
        let input = ontology(
            "SubClassOf(owl:Thing ObjectUnionOf(ObjectSomeValuesFrom(:q :P) ObjectSomeValuesFrom(:q :Q)))
             SubClassOf(:Child :A)
             SubClassOf(:W ObjectMaxCardinality(2 :p))
             SubClassOf(:W ObjectMinCardinality(2 :p))
             DisjointClasses(:W2 ObjectComplementOf(ObjectMinCardinality(2 :p)))
             SubClassOf(:W2 ObjectMaxCardinality(2 :p))
             Declaration(Class(:P)) Declaration(Class(:Q)) Declaration(Class(:A))",
        );
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let (base, triggers): (Vec<_>, Vec<_>) = refs
            .into_iter()
            .partition(|ax| dl::is_horn_polled(ax, &mut || Ok::<(), Error>(())).unwrap());
        let slots = slots(&triggers, &s).unwrap().unwrap();
        let heads = heads(&triggers, true, true, &s).unwrap().unwrap();
        let plain = plain(
            &slots,
            &heads,
            &base,
            base.len(),
            &triggers,
            &tax,
            &rows,
            &[],
            &[],
            &s,
        )
        .unwrap()
        .unwrap();
        let n = tax.nodes().len();
        let child = tax.node_of(&class("Child")).unwrap();
        let mut cap = Cap::new(n, &s).unwrap();
        cap.extras.fill(Some(Vec::new()));
        cap.extras[child] = None;
        let local = LocalBase::build(&base, &slots, &plain, &cap, &rows, &s)
            .unwrap()
            .unwrap();
        let mut ra = RootAlt {
            alt_zones: vec![true; plain.zones.len()],
            open_nodes: vec![false; n],
            open_ancestors: local.ancestors.clone(),
        };
        ra.open_nodes[child] = true;
        let collect = |parts: &[&Marked<'_>]| {
            let mut out: Vec<_> = parts
                .iter()
                .flat_map(|p| p.kept.iter().copied().chain(&p.owned))
                .filter(|k| !assertion(k))
                .cloned()
                .collect();
            out.sort();
            out
        };
        for alt in [Some(&ra), None] {
            let whole = marked(&base, &[], &slots, &plain, alt, &[], &[], &[], &s)
                .unwrap()
                .unwrap();
            let delta = local.delta(&[], &slots, &plain, alt, &s).unwrap().unwrap();
            let mut generated = Marked {
                kept: Vec::new(),
                owned: Vec::new(),
            };
            let mut groups = Groups::new(&plain, alt, Some(&local.affected), &s).unwrap();
            for x in 0..n {
                assert!(groups.emit(x, &mut generated.owned, &s).unwrap());
            }
            assert_eq!(
                collect(&[&whole]),
                collect(&[&local.fixed, &delta, &generated])
            );
            assert_lazy_superset(&local, &delta, &whole, &mut groups, &plain, &s);
        }
    }

    #[test]
    fn result_probes_keep_guards_off_nested_targets_and_mark_their_children() {
        let axioms = ontology(
            "SubClassOf(:P ObjectSomeValuesFrom(:r :A))
             SubClassOf(ObjectSomeValuesFrom(:r :A) :T)
             SubClassOf(ObjectSomeValuesFrom(:s :T) :U)
             SubClassOf(:D :T)
             SubClassOf(:W ObjectSomeValuesFrom(:s :D))
             SubClassOf(:Z :Active)
             SubClassOf(:Active :U)",
        );
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let slots = slots(&refs, &s).unwrap().unwrap();
        let plan = || {
            plain(
                &slots,
                &[],
                &refs,
                refs.len(),
                &[],
                &tax,
                &rows,
                &[],
                &[],
                &s,
            )
            .unwrap()
            .unwrap()
        };
        let mut p = plan();
        assert!(
            p.isolate_results(&refs, &[], rows.top as usize, &s)
                .unwrap()
        );
        for name in ["T", "U", "A", "P", "Active", "D", "W", "Z"] {
            assert_eq!(
                p.passive(tax.node_of(&class(name)).unwrap()),
                matches!(name, "T" | "U"),
                "{name}"
            );
        }
        let output = marked(&refs, &[], &slots, &p, None, &[], &[], &[], &s)
            .unwrap()
            .unwrap();
        let t = C::Class(class("T"));
        assert!(
            output
                .owned
                .contains(&K::SubClassOf(probe(&class("T")), t.clone()))
        );
        assert!(!output.owned.contains(&K::SubClassOf(t, made())));
        let cancel = Limits {
            cancelled: Some(std::sync::Arc::new(|| true)),
            ..Limits::default()
        };
        let gate = |_: usize| false;
        let refused = Meter::new(Some(&gate));
        let check = |meter, limits, start| {
            let scratch = Scratch {
                meter,
                limits,
                work: Cell::new(start),
            };
            plan().isolate_results(&refs, &[], rows.top as usize, &scratch)
        };
        assert!(matches!(
            check(&refused, &limits, 0),
            Err(Error::Memory { .. })
        ));
        assert_eq!(refused.live(), 0);
        assert!(matches!(check(&meter, &cancel, 31), Err(Error::Cancelled)));
        assert!(!check(&meter, &limits, ROW_WORK).unwrap());
    }

    #[test]
    fn slot_alignment_reads_each_filler_once_and_keeps_the_pairwise_answer() {
        // Slots over two properties. Over `p`, `F1` is below `F2`, `F3` and `F4` are both
        // below the filler `F0` of a third slot, and `F5` is beside them all. `F1` and
        // `F4` are also fillers over `q`, where no third slot joins them.
        let axioms = ontology(
            "SubClassOf(:H0 ObjectMaxCardinality(2 :p :F0))
             SubClassOf(:H1 ObjectMaxCardinality(2 :p :F1))
             SubClassOf(:H2 ObjectMaxCardinality(3 :p :F2))
             SubClassOf(:H3 ObjectMaxCardinality(2 :p :F3))
             SubClassOf(:H4 ObjectMaxCardinality(2 :p :F4))
             SubClassOf(:H5 ObjectMaxCardinality(2 :p :F5))
             SubClassOf(:H6 ObjectMaxCardinality(2 :q :F1))
             SubClassOf(:H7 ObjectMaxCardinality(2 :q :F4))
             SubClassOf(:F1 :F2)
             SubClassOf(:F3 :F0)
             SubClassOf(:F4 :F0)",
        );
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let slots = slots(&refs, &s).unwrap().unwrap();
        let n = slots.list.len();
        assert_eq!(n, 8);
        let work = s.work.get();
        let p = plain(
            &slots,
            &[],
            &refs,
            refs.len(),
            &[],
            &tax,
            &rows,
            &[],
            &[],
            &s,
        )
        .unwrap()
        .unwrap();
        // the definition, with a search of the taxonomy for every filler it reads
        let node = |k: &Class| {
            tax.node_of(k)
                .filter(|&x| x != rows.bottom as usize)
                .map(|x| x as u32)
        };
        let mut seen = [0usize; 2];
        let mut same_property = 0;
        for (a, one) in slots.list.iter().enumerate() {
            for (b, other) in slots.list.iter().enumerate() {
                let related = a != b && one.property == other.property;
                same_property += usize::from(related);
                let want = related
                    && match (node(&one.filler), node(&other.filler)) {
                        (Some(x), Some(y)) => {
                            rows.has(x, y)
                                || rows.has(y, x)
                                || slots.list.iter().any(|third| {
                                    third.property == one.property
                                        && node(&third.filler)
                                            .is_some_and(|z| rows.has(x, z) && rows.has(y, z))
                                })
                        }
                        _ => false,
                    };
                assert_eq!(p.aligned[a * n + b], want, "slots {a} and {b}");
                seen[usize::from(want)] += usize::from(related);
            }
        }
        // six slots over `p` and two over `q`, of which some pairs align and some do not
        assert_eq!(same_property, 6 * 5 + 2);
        assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");
        let name = |f: &str, prop: &str| {
            slots
                .list
                .iter()
                .position(|slot| {
                    slot.filler == class(f)
                        && slot.property
                            == ObjectPropertyExpression::Property(ObjectProperty::new(format!(
                                "urn:bounds:{prop}"
                            )))
                })
                .unwrap_or_else(|| panic!("the slot of {f} over {prop}"))
        };
        let aligned = |a: usize, b: usize| p.aligned[a * n + b];
        assert!(aligned(name("F1", "p"), name("F2", "p")));
        assert!(
            aligned(name("F3", "p"), name("F4", "p")),
            "below a third slot"
        );
        assert!(!aligned(name("F1", "p"), name("F5", "p")));
        assert!(
            !aligned(name("F1", "q"), name("F4", "q")),
            "the third slot is over p"
        );
        assert!(!aligned(name("F1", "p"), name("F1", "q")));
        // each pair of slots over one property costs a step, as it did
        assert!(s.work.get() - work >= same_property);
        let gate = |_: usize| false;
        let refused = Meter::new(Some(&gate));
        let scratch = Scratch {
            meter: &refused,
            limits: &limits,
            work: Cell::new(0),
        };
        assert!(matches!(
            plain(
                &slots,
                &[],
                &refs,
                refs.len(),
                &[],
                &tax,
                &rows,
                &[],
                &[],
                &scratch
            ),
            Err(Error::Memory { .. })
        ));
        assert_eq!(refused.live(), 0);
    }

    #[test]
    fn result_probe_refuses_before_allocating_a_long_name() {
        const LONG: usize = 1 << 20;
        let k = Class::new(format!("urn:{}", "t".repeat(LONG)));
        let ax = K::SubClassOf(C::Class(class("D")), C::Class(k.clone()));
        let refs = [&ax];
        let limits = Limits::default();
        let setup = Meter::new(None);
        let s = Scratch {
            meter: &setup,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let slots = slots(&refs, &s).unwrap().unwrap();
        let mut p = plain(&slots, &[], &refs, 1, &[], &tax, &rows, &[], &[], &s)
            .unwrap()
            .unwrap();
        assert!(
            p.isolate_results(&refs, &[], rows.top as usize, &s)
                .unwrap()
        );
        assert!(p.passive(tax.node_of(&k).unwrap()));

        let gate = |n| n <= LONG / 2;
        let meter = Meter::new(Some(&gate));
        let scratch = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let (result, sample) =
            measure_allocations(|| marked(&refs, &[], &slots, &p, None, &[], &[], &[], &scratch));
        assert!(matches!(result, Err(Error::Memory { .. })));
        assert!(sample.peak <= LONG / 2, "{sample:?}");
    }

    #[test]
    fn probe_intersection_releases_partial_tree_on_refusal() {
        const LONG: usize = 1 << 20;
        let marks = [
            made(),
            C::Class(Class::new(format!("urn:{}", "m".repeat(LONG)))),
        ];
        let sub = C::Class(class("D"));
        let sup = probe(&class("D"));
        let gate = |n| n <= LONG / 2;
        let meter = Meter::new(Some(&gate));
        let limits = Limits::default();
        let scratch = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut out = Vec::new();
        let (result, sample) =
            measure_allocations(|| probe_below(&mut out, &sub, &marks, &sup, &scratch));
        assert!(matches!(result, Err(Error::Memory { .. })));
        assert!(sample.peak <= LONG / 2, "{sample:?}");
        assert!(out.is_empty());
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn leaf_cover_admits_operands_before_cloning_heads_and_spans() {
        const LONG: usize = 1 << 20;
        let union = K::DisjointUnion(
            class("U"),
            [
                C::Class(Class::new("a".repeat(LONG))),
                C::Class(Class::new("b".repeat(LONG))),
            ]
            .into(),
        );
        let limits = Limits::default();
        let setup = Meter::new(None);
        let s = Scratch {
            meter: &setup,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut owned = MeteredAxioms::new(&setup);
        let mapped = guarded_unions(&[&union], &mut owned, &s).unwrap().unwrap();
        let forward = [mapped[2]];
        let input = ontology(
            "SubClassOf(:T :U) SubClassOf(:T :V)
             SubClassOf(:V ObjectUnionOf(:E :F))
             SubClassOf(:T ObjectMaxCardinality(2 :r :U))",
        );
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let slots = slots(&refs, &s).unwrap().unwrap();
        let mut clauses = forward.to_vec();
        clauses.extend(
            refs.iter()
                .copied()
                .filter(|ax| matches!(ax, K::SubClassOf(_, C::ObjectUnionOf(_)))),
        );
        let guards = heads(&clauses, true, true, &s).unwrap().unwrap();
        let plain = plain(
            &slots,
            &guards,
            &refs,
            refs.len(),
            &clauses,
            &tax,
            &rows,
            &[],
            &[],
            &s,
        )
        .unwrap()
        .unwrap();
        assert_eq!(plain.zones.len(), 2);
        for step in 0..3 {
            for allowed in [LONG / 2, 2 * LONG + LONG / 2] {
                let gate = |n| n <= allowed;
                let meter = Meter::new(Some(&gate));
                let scratch = Scratch {
                    meter: &meter,
                    limits: &limits,
                    work: Cell::new(0),
                };
                let mut zones = Vec::with_capacity(guards.len());
                let spec = RotSpec {
                    rot: 1,
                    tax: &tax,
                    rows: &rows,
                    active: None,
                };
                let (result, sample) = measure_allocations(|| {
                    if step == 0 {
                        heads(&clauses, true, true, &scratch).map(|_| ())
                    } else {
                        let root = (step == 2).then_some((RootAltPick::Rot(spec), &mut zones));
                        parted(
                            &clauses, &slots, &guards, &plain, 0, None, None, root, true, &scratch,
                        )
                        .map(|_| ())
                    }
                });
                assert!(
                    matches!(result, Err(Error::Memory { .. })),
                    "{step} {allowed}"
                );
                assert!(sample.peak <= allowed, "{step} {allowed} {sample:?}");
                assert_eq!(meter.live(), 0);
            }
        }
    }

    #[test]
    fn leaf_slot_grouping_admits_and_polls_generated_conflicts() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let input = ontology(
            "InverseFunctionalObjectProperty(:other) DisjointUnion(:U :L :R)
             SubClassOf(:L :U) SubClassOf(:R :U) Declaration(Class(:X))",
        );
        let limits = Limits::default();
        let meter = Meter::new(None);
        let setup = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let base = *refs
            .iter()
            .find(|a| matches!(a, K::InverseFunctionalObjectProperty(_)))
            .unwrap();
        let union = *refs
            .iter()
            .find(|a| matches!(a, K::DisjointUnion(..)))
            .unwrap();
        let mut owned = MeteredAxioms::new(&meter);
        let mapped = guarded_unions(&[union], &mut owned, &setup)
            .unwrap()
            .unwrap();
        let property = ObjectPropertyExpression::Property(ObjectProperty::new("p".repeat(1 << 17)));
        let mut assertions = Vec::new();
        let mut names = Vec::new();
        for i in 0..32 {
            let h = class(&format!("X{i}"));
            names.push(K::SubClassOf(C::Class(h.clone()), C::Class(class("X"))));
            for f in ["L", "R"] {
                assertions.push(K::SubClassOf(
                    C::Class(h.clone()),
                    C::ObjectSomeValuesFrom(property.clone(), Box::new(C::Class(class(f)))),
                ));
            }
        }
        let mut lower = refs.clone();
        lower.extend(names.iter());
        let tax = classify(&lower, &limits).0.taxonomy;
        let rows = closure(&tax, false, &setup).unwrap().unwrap();
        let max = K::SubClassOf(
            C::Class(class("X")),
            C::ObjectMaxCardinality(2, property, Some(Box::new(C::Class(class("U"))))),
        );
        let triggers = [mapped[3], &max];
        let slots = slots(&triggers, &setup).unwrap().unwrap();
        let mut held = vec![base];
        held.extend(assertions.iter());
        let grant = 1 << 19;
        let gate = |n| n <= grant;
        let bounded = Meter::new(Some(&gate));
        let scratch = Scratch {
            meter: &bounded,
            limits: &limits,
            work: Cell::new(0),
        };
        let (result, sample) = measure_allocations(|| {
            plain(
                &slots,
                &[],
                &held,
                held.len(),
                &triggers,
                &tax,
                &rows,
                &[],
                &[],
                &scratch,
            )
        });
        let plan = result.unwrap().unwrap();
        assert!(!plan.extra_parts.is_empty());
        assert!(sample.peak <= grant, "{sample:?}");
        drop(plan);

        // Entries past the base prefix need visiting only while collecting
        // fillers. A large repeated tail must be cancellable in that walk.
        let run = |input: &[&K], stop: usize| {
            let n = Arc::new(AtomicUsize::new(0));
            let seen = n.clone();
            let limits = Limits {
                cancelled: Some(Arc::new(move || {
                    seen.fetch_add(1, Ordering::Relaxed) >= stop
                })),
                ..Limits::default()
            };
            let meter = Meter::new(None);
            let s = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(0),
            };
            let result = plain(&slots, &[], input, 1, &triggers, &tax, &rows, &[], &[], &s);
            (result.map(|r| r.is_some()), n.load(Ordering::Relaxed))
        };
        let (control, polls) = run(&held, usize::MAX);
        assert!(control.unwrap());
        held.extend(std::iter::repeat_n(
            &assertions[0],
            (polls + 2) * RANGE_POLL_STEP,
        ));
        assert!(matches!(run(&held, polls).0, Err(Error::Cancelled)));
    }

    #[test]
    fn leaf_overlapping_slots_replace_without_growing_a_full_map() {
        let input = ontology(
            "InverseFunctionalObjectProperty(:other) DisjointUnion(:U :L :R)
             SubClassOf(:U :F)
             SubClassOf(:X ObjectMaxCardinality(2 :r :U))
             SubClassOf(:X ObjectMaxCardinality(2 :r :F))
             SubClassOf(:H1 :X) SubClassOf(:H2 :X) SubClassOf(:H3 :X)
             SubClassOf(:H1 ObjectSomeValuesFrom(:r :L)) SubClassOf(:H1 ObjectSomeValuesFrom(:r :R))
             SubClassOf(:H2 ObjectSomeValuesFrom(:r :L)) SubClassOf(:H2 ObjectSomeValuesFrom(:r :R))
             SubClassOf(:H3 ObjectSomeValuesFrom(:r :L)) SubClassOf(:H3 ObjectSomeValuesFrom(:r :R))",
        );
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let (raw, mut held): (Vec<_>, Vec<_>) = input.iter().map(|a| &a.kind).partition(|a| {
            matches!(
                a,
                K::DisjointUnion(..) | K::SubClassOf(_, C::ObjectMaxCardinality(..))
            )
        });
        let mut owned = MeteredAxioms::new(&meter);
        let mapped = guarded_unions(&raw, &mut owned, &s).unwrap().unwrap();
        let mut triggers = Vec::new();
        for ax in mapped {
            match ax {
                K::SubClassOf(_, C::Class(_)) => held.push(ax),
                K::SubClassOf(_, C::ObjectUnionOf(_)) => {}
                _ => triggers.push(ax),
            }
        }
        let tax = classify(&held, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let slots = slots(&triggers, &s).unwrap().unwrap();
        assert_eq!(slots.list.len(), 2);
        let plan = plain(
            &slots,
            &[],
            &held,
            held.len(),
            &triggers,
            &tax,
            &rows,
            &[],
            &[],
            &s,
        )
        .unwrap()
        .unwrap();
        let parts = plan.extra_parts.get(&slots.list[0].property).unwrap();
        assert_eq!(parts.len(), 3);
        assert!(parts.values().all(|&v| v == (1, 2)));
        // The third distinct key fills the first allocation. The second
        // slot must only replace the value, even when that table is full.
        let mut once = FxHashMap::default();
        for (&key, &value) in parts {
            s.hash_map_insert(&mut once, key, value).unwrap();
        }
        assert_eq!(parts.capacity(), once.capacity());
    }

    #[test]
    fn leaf_unrelated_covers_leave_work_for_slot_grouping() {
        use std::fmt::Write;
        // At this scale a full product of filler pairs and covers costs
        // 1,048,512 units before collecting the triples or reading any rows.
        let mut body = String::from("SubClassOf(:X ObjectMaxCardinality(2 :r :F)) ");
        for i in 0..128 {
            write!(
                body,
                "SubClassOf(:A{i} :F) SubClassOf(:X ObjectSomeValuesFrom(:r :A{i}))
                           DisjointUnion(:U{i} :L{i} :R{i}) "
            )
            .unwrap();
        }
        let input = ontology(&body);
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let (raw, mut held): (Vec<_>, Vec<_>) = input.iter().map(|a| &a.kind).partition(|a| {
            matches!(
                a,
                K::DisjointUnion(..) | K::SubClassOf(_, C::ObjectMaxCardinality(..))
            )
        });
        let mut owned = MeteredAxioms::new(&meter);
        let mapped = guarded_unions(&raw, &mut owned, &s).unwrap().unwrap();
        let mut triggers = Vec::new();
        for ax in mapped {
            match ax {
                K::SubClassOf(_, C::Class(_)) => held.push(ax),
                K::SubClassOf(_, C::ObjectUnionOf(_)) => {}
                _ => triggers.push(ax),
            }
        }
        assert_eq!(triggers.len(), 129);
        let tax = classify(&held, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let slots = slots(&triggers, &s).unwrap().unwrap();
        let related = K::DisjointClasses([C::Class(class("A0")), C::Class(class("A1"))].into());
        for expected in [0, 1] {
            s.work.set(ROW_WORK - (1 << 20));
            let plan = plain(
                &slots,
                &[],
                &held,
                held.len(),
                &triggers,
                &tax,
                &rows,
                &[],
                &[],
                &s,
            )
            .unwrap()
            .expect("unrelated covers exhausted the row limit");
            assert_eq!(
                plan.extra_parts.values().map(|m| m.len()).sum::<usize>(),
                expected
            );
            assert!(s.spend(RANGE_POLL_STEP).unwrap());
            triggers.push(&related);
        }
    }

    #[test]
    fn leaf_shared_wide_fillers_keep_work_for_slot_grouping() {
        use std::fmt::Write;
        let mut body = String::from("DisjointUnion(:U :L :R) SubClassOf(:A :M) SubClassOf(:B :M) ");
        for i in 0..16 {
            write!(
                body,
                "SubClassOf(:X ObjectMaxCardinality(2 :r :F{i})) SubClassOf(:M :F{i}) "
            )
            .unwrap();
        }
        for i in 0..256 {
            write!(body, "SubClassOf(:M :P{i}) ").unwrap();
        }
        for i in 0..128 {
            write!(
                body,
                "SubClassOf(:H{i} :X) SubClassOf(:H{i} ObjectSomeValuesFrom(:r :A))
                           SubClassOf(:H{i} ObjectSomeValuesFrom(:r :B)) "
            )
            .unwrap();
        }
        // Reading just the 256 common parents for each holder, slot and
        // filler would cost the entire allowance. Also check that the same
        // wide rows still separate when their ancestors are opposite sides.
        for (extra, expected) in [("", 0), ("SubClassOf(:A :L) SubClassOf(:B :R)", 128)] {
            let input = ontology(&format!("{body}{extra}"));
            let limits = Limits::default();
            let meter = Meter::new(None);
            let s = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(0),
            };
            let (raw, mut held): (Vec<_>, Vec<_>) = input.iter().map(|a| &a.kind).partition(|a| {
                matches!(
                    a,
                    K::DisjointUnion(..) | K::SubClassOf(_, C::ObjectMaxCardinality(..))
                )
            });
            let mut owned = MeteredAxioms::new(&meter);
            let mut triggers = Vec::new();
            for ax in guarded_unions(&raw, &mut owned, &s).unwrap().unwrap() {
                match ax {
                    K::SubClassOf(_, C::Class(_)) => held.push(ax),
                    K::SubClassOf(_, C::ObjectUnionOf(_)) => {}
                    _ => triggers.push(ax),
                }
            }
            assert_eq!(triggers.len(), 17);
            let tax = classify(&held, &limits).0.taxonomy;
            let rows = closure(&tax, false, &s).unwrap().unwrap();
            for k in ["A", "B"] {
                assert!(rows.above[tax.node_of(&class(k)).unwrap()].len() >= 256);
            }
            let slots = slots(&triggers, &s).unwrap().unwrap();
            assert_eq!(slots.list.len(), 16);
            s.work.set(ROW_WORK - (1 << 20));
            let plan = plain(
                &slots,
                &[],
                &held,
                held.len(),
                &triggers,
                &tax,
                &rows,
                &[],
                &[],
                &s,
            )
            .unwrap()
            .expect("shared wide fillers exhausted the row limit");
            let parts = plan.extra_parts.get(&slots.list[0].property);
            assert_eq!(parts.map_or(0, |m| m.len()), expected);
            if let Some(parts) = parts {
                assert!(parts.values().all(|&part| part == (15, 2)));
            }
            assert!(s.spend(RANGE_POLL_STEP).unwrap());
        }
    }

    #[test]
    fn leaf_slot_member_work_survives_either_cover_order() {
        use std::fmt::Write;
        let mut body = String::from(
            "DisjointUnion(:U0 :X :Y) DisjointUnion(:U1 :B :C)
             SubClassOf(:B :Y) SubClassOf(:H ObjectSomeValuesFrom(:r :B)) ",
        );
        for i in 0..16 {
            write!(
                body,
                "SubClassOf(:U0 :P{i}) SubClassOf(:H ObjectMaxCardinality(3 :r :P{i})) "
            )
            .unwrap();
        }
        for i in 0..256 {
            for (prefix, parent) in [("A", "Y"), ("F", "X")] {
                write!(
                    body,
                    "SubClassOf(:{prefix}{i} :{parent}) SubClassOf(:{prefix}{i} :C)
                    SubClassOf(:H ObjectSomeValuesFrom(:r :{prefix}{i})) "
                )
                .unwrap();
            }
        }
        // C's opposite B blocks the second bucket. If X comes first, each
        // F scans all 256 A members of Y before reaching B in that bucket.
        check_slot_member_work(&body, 16, &["C", "X"], &[("H", "B", "F")]);
    }

    #[test]
    fn leaf_slot_member_work_stops_per_bucket_for_both_holders() {
        use std::fmt::Write;
        // H1 and H2 need opposite cover orders to find the singleton
        // first. Both must skip the rest of an already blocked bucket.
        let mut body = String::from(
            "DisjointUnion(:U0 :C :Y) DisjointUnion(:U1 :B :Z)
             SubClassOf(:B :Y) SubClassOf(:C :Z)
             SubClassOf(:H1 ObjectSomeValuesFrom(:r :B))
             SubClassOf(:H2 ObjectSomeValuesFrom(:r :C)) ",
        );
        for i in 0..8 {
            write!(
                body,
                "SubClassOf(:U0 :P{i})
                SubClassOf(:H1 ObjectMaxCardinality(3 :r :P{i}))
                SubClassOf(:H2 ObjectMaxCardinality(3 :r :P{i})) "
            )
            .unwrap();
        }
        for i in 0..256 {
            write!(
                body,
                "SubClassOf(:A{i} :Y) SubClassOf(:A{i} :Z)
                SubClassOf(:F{i} :C) SubClassOf(:G{i} :B)
                SubClassOf(:H1 ObjectSomeValuesFrom(:r :A{i}))
                SubClassOf(:H1 ObjectSomeValuesFrom(:r :F{i}))
                SubClassOf(:H2 ObjectSomeValuesFrom(:r :A{i}))
                SubClassOf(:H2 ObjectSomeValuesFrom(:r :G{i})) "
            )
            .unwrap();
        }
        check_slot_member_work(
            &body,
            8,
            &["B", "C", "Y", "Z"],
            &[("H1", "B", "F"), ("H2", "C", "G")],
        );
    }

    fn check_slot_member_work(
        body: &str,
        slot_count: usize,
        order: &[&str],
        holders: &[(&str, &str, &str)],
    ) {
        let input = ontology(body);
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let (raw, mut held): (Vec<_>, Vec<_>) = input.iter().map(|a| &a.kind).partition(|a| {
            matches!(
                a,
                K::DisjointUnion(..) | K::SubClassOf(_, C::ObjectMaxCardinality(..))
            )
        });
        let mut owned = MeteredAxioms::new(&meter);
        let mut triggers = Vec::new();
        let mut pairs = Vec::new();
        for ax in guarded_unions(&raw, &mut owned, &s).unwrap().unwrap() {
            match ax {
                K::SubClassOf(_, C::Class(_)) => held.push(ax),
                K::SubClassOf(_, C::ObjectUnionOf(_)) => {}
                K::DisjointClasses(_) => pairs.push(ax),
                _ => triggers.push(ax),
            }
        }
        assert_eq!(pairs.len(), 2);
        pairs.sort_unstable();
        triggers.extend(pairs);
        let restrictions = slot_count * holders.len();
        assert_eq!(triggers.len(), restrictions + 2);
        let tax = classify(&held, &limits).0.taxonomy;
        let node = |k: &str| tax.node_of(&class(k)).unwrap();
        assert!(order.windows(2).all(|w| node(w[0]) < node(w[1])));
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let slots = slots(&triggers, &s).unwrap().unwrap();
        assert_eq!(slots.list.len(), slot_count);
        for _ in 0..2 {
            s.work.set(ROW_WORK - (1 << 20));
            let plan = plain(
                &slots,
                &[],
                &held,
                held.len(),
                &triggers,
                &tax,
                &rows,
                &[],
                &[],
                &s,
            )
            .unwrap()
            .expect("cover order exhausted the row limit");
            let parts = plan.extra_parts.get(&slots.list[0].property).unwrap();
            assert_eq!(parts.len(), 257 * holders.len());
            for &(holder, singleton, family) in holders {
                let h = node(holder);
                assert_eq!(parts[&(h, node(singleton))], (slot_count - 1, 2));
                for i in 0..256 {
                    let f = node(&format!("{family}{i}"));
                    assert_eq!(parts[&(h, f)], (slot_count - 1, 3));
                }
            }
            assert!(s.spend(RANGE_POLL_STEP).unwrap());
            triggers[restrictions..].reverse();
        }
    }

    #[test]
    fn leaf_inverse_slot_follows_mirrored_superproperties() {
        for edges in [
            "SubObjectPropertyOf(ObjectInverseOf(:r) ObjectInverseOf(:s))",
            "SubObjectPropertyOf(:r :s)",
            "EquivalentObjectProperties(:r :peer) SubObjectPropertyOf(:peer :s)",
            "SubObjectPropertyOf(:r ObjectInverseOf(:mid)) EquivalentObjectProperties(:mid ObjectInverseOf(:s))",
        ] {
            let input = ontology(&format!(
                "{edges} ObjectPropertyRange(ObjectInverseOf(:s) :Tag)
                 ObjectPropertyRange(:s :Other) SubObjectPropertyOf(:below :r)
                 ObjectPropertyRange(ObjectInverseOf(:below) :Below)
                 SubClassOf(:U ObjectUnionOf(:L :R))
                 SubClassOf(:X ObjectExactCardinality(2 ObjectInverseOf(:r) :F))"
            ));
            let limits = Limits::default();
            let meter = Meter::new(None);
            let s = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(0),
            };
            let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
            let tax = classify(&refs, &limits).0.taxonomy;
            let rows = closure(&tax, false, &s).unwrap().unwrap();
            let (triggers, held): (Vec<_>, Vec<_>) = refs.iter().copied().partition(|ax| {
                matches!(
                    ax,
                    K::SubClassOf(_, C::ObjectExactCardinality(..) | C::ObjectUnionOf(_))
                )
            });
            let heads = heads(&triggers, true, true, &s).unwrap().unwrap();
            let slots = slots(&triggers, &s).unwrap().unwrap();
            let plan = plain(
                &slots,
                &heads,
                &held,
                held.len(),
                &triggers,
                &tax,
                &rows,
                &[],
                &[],
                &s,
            )
            .unwrap()
            .unwrap();
            assert!(plan.made_roles.is_none());
            assert!(plan.above[tax.node_of(&class("Tag")).unwrap()], "{edges}");
            for k in ["Other", "Below"] {
                assert!(!plan.above[tax.node_of(&class(k)).unwrap()], "{edges} {k}");
            }
        }
    }

    const LONG_ROLE: usize = 1 << 20;

    fn reverse_count() -> K {
        K::SubClassOf(
            C::ObjectExactCardinality(
                2,
                ObjectPropertyExpression::Property(ObjectProperty::new("p".repeat(LONG_ROLE))),
                Some(Box::new(C::Class(class("F")))),
            ),
            C::Class(class("X")),
        )
    }

    #[test]
    fn leaf_counted_head_admits_the_property_before_reading_choices() {
        let ax = reverse_count();
        let gate = |n| n <= LONG_ROLE / 2;
        let bounded = Meter::new(Some(&gate));
        let s = Scratch {
            meter: &bounded,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        let (result, sample) = measure_allocations(|| heads(&[&ax], true, true, &s));
        assert!(matches!(result, Err(Error::Memory { .. })), "{sample:?}");
        assert!(sample.peak <= LONG_ROLE / 2, "{sample:?}");
        assert_eq!(bounded.live(), 0);
    }

    #[test]
    fn leaf_reverse_count_admits_both_property_copies() {
        let ax = reverse_count();
        let input = ontology("Declaration(Class(:F)) Declaration(Class(:X))");
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let meter = Meter::new(None);
        let setup = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &setup).unwrap().unwrap();
        let slots = slots(&[&ax], &setup).unwrap().unwrap();
        let heads = heads(&[&ax], true, true, &setup).unwrap().unwrap();
        assert_eq!(heads.len(), 1);
        let plan = plain(
            &slots,
            &heads,
            &[],
            0,
            &[&ax],
            &tax,
            &rows,
            &[],
            &[],
            &setup,
        )
        .unwrap()
        .unwrap();
        let allowed = LONG_ROLE + LONG_ROLE / 2;
        let gate = |n| n <= allowed;
        let bounded = Meter::new(Some(&gate));
        let s = Scratch {
            meter: &bounded,
            limits: &limits,
            work: Cell::new(0),
        };
        let (result, sample) = measure_allocations(|| {
            parted(&[&ax], &slots, &heads, &plan, 0, None, None, None, true, &s)
        });
        assert!(matches!(result, Err(Error::Memory { .. })));
        assert!(sample.peak <= allowed, "{sample:?}");
        assert_eq!(bounded.live(), 0);
    }

    #[test]
    fn leaf_counted_split_admits_all_property_copies() {
        const LONG: usize = 1 << 20;
        let ax = K::SubClassOf(
            C::Class(class("X")),
            C::ObjectExactCardinality(
                2,
                ObjectPropertyExpression::Property(ObjectProperty::new("p".repeat(LONG))),
                Some(Box::new(C::Class(class("F")))),
            ),
        );
        let input = ontology("Declaration(Class(:F)) Declaration(Class(:X))");
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let meter = Meter::new(None);
        let setup = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &setup).unwrap().unwrap();
        let slots = slots(&[&ax], &setup).unwrap().unwrap();
        let plan = plain(&slots, &[], &[], 0, &[&ax], &tax, &rows, &[], &[], &setup)
            .unwrap()
            .unwrap();
        let allowed = LONG + LONG / 2;
        let gate = |n| n <= allowed;
        let bounded = Meter::new(Some(&gate));
        let s = Scratch {
            meter: &bounded,
            limits: &limits,
            work: Cell::new(0),
        };
        let (result, sample) = measure_allocations(|| {
            parted(&[&ax], &slots, &[], &plan, 0, None, None, None, true, &s)
        });
        assert!(matches!(result, Err(Error::Memory { .. })));
        assert!(sample.peak <= allowed, "{sample:?}");
        assert_eq!(bounded.live(), 0);
    }

    #[test]
    fn leaf_only_slot_ranges_and_stated_superproperties_withhold_made() {
        let input = ontology(
            "InverseFunctionalObjectProperty(:other)
             SubObjectPropertyOf(:sub :r) SubObjectPropertyOf(:r :mid)
             EquivalentObjectProperties(:mid :peer :peer2)
             SubObjectPropertyOf(:peer2 :sup) SubObjectPropertyOf(:sup :mid)
             ObjectPropertyRange(:other :Spare) ObjectPropertyRange(:sub :Below)
             ObjectPropertyRange(:r :Tag) ObjectPropertyRange(:sup :Tag)
             ObjectPropertyRange(:sup :Parent) ObjectPropertyRange(:peer :ViaPeer)
             ObjectPropertyRange(:other :Tag)
             SubClassOf(:Tag :Ancestor) SubClassOf(:Tag ObjectUnionOf(:P :Q))
             SubClassOf(:X ObjectExactCardinality(2 :r :F))",
        );
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let (triggers, mut held): (Vec<_>, Vec<_>) = refs.iter().copied().partition(|ax| {
            matches!(
                ax,
                K::SubClassOf(_, C::ObjectExactCardinality(..) | C::ObjectUnionOf(_))
            )
        });
        let heads = heads(&triggers, true, true, &s).unwrap().unwrap();
        let slots = slots(&triggers, &s).unwrap().unwrap();
        for _ in 0..2 {
            let result = plain(
                &slots,
                &heads,
                &held,
                held.len(),
                &triggers,
                &tax,
                &rows,
                &[],
                &[],
                &s,
            )
            .unwrap()
            .unwrap();
            assert!(result.made_roles.is_none());
            for name in ["Tag", "Ancestor", "P", "Q", "Parent", "ViaPeer"] {
                let id = tax.node_of(&class(name)).unwrap();
                assert!(result.above[id] && result.probed[id], "{name}");
            }
            for name in ["Spare", "Below"] {
                let id = tax.node_of(&class(name)).unwrap();
                assert!(!result.above[id], "{name}");
            }
            held.reverse();
        }
    }

    #[test]
    fn leaf_paired_guards_choose_endpoints_and_separate_root_alternates() {
        let input = ontology(
            "DisjointUnion(:Z :L :R)
             SubClassOf(:U ObjectUnionOf(:A :B)) SubClassOf(:V ObjectUnionOf(:B :C))
             SubClassOf(:W ObjectUnionOf(:C :D))
             SubClassOf(:T :U) SubClassOf(:T :V) SubClassOf(:T :W)
             ObjectPropertyDomain(:p ObjectUnionOf(:P :Q))
             DisjointClasses(ObjectSomeValuesFrom(:q :P) ObjectSomeValuesFrom(:g :E))
             SubClassOf(:Pair ObjectExactCardinality(2 :s :F))",
        );
        let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&refs, &limits).0.taxonomy;
        let rows = closure(&tax, false, &s).unwrap().unwrap();
        let (base, triggers): (Vec<_>, Vec<_>) = refs
            .into_iter()
            .partition(|ax| dl::is_horn_polled(ax, &mut || Ok::<(), Error>(())).unwrap());
        let slots = slots(&triggers, &s).unwrap().unwrap();
        let mut owned = MeteredAxioms::new(&meter);
        let mapped = guarded_unions(&triggers, &mut owned, &s).unwrap().unwrap();
        assert!(mapped.len() > triggers.len());
        let heads = heads(&mapped, true, true, &s).unwrap().unwrap();
        let plain = plain(
            &slots,
            &heads,
            &base,
            base.len(),
            &mapped,
            &tax,
            &rows,
            &[],
            &[],
            &s,
        )
        .unwrap()
        .unwrap();
        let masks = property_masks(&base, &heads, &s).unwrap().unwrap();
        let property = heads.iter().position(|h| h.group_id & 1 == 1).unwrap();
        let z = plain.zone_of_clause[property].unwrap();
        assert!(masks[0][property]);
        for (pass, choices) in [
            ["A", "B", "C"],
            ["B", "C", "D"],
            ["A", "B", "D"],
            ["B", "C", "D"],
        ]
        .into_iter()
        .enumerate()
        {
            let pick = pass % 2;
            let spec = RotSpec {
                rot: 1 - pick,
                tax: &tax,
                rows: &rows,
                active: Some(&masks[pick]),
            };
            let mut zones = Vec::new();
            let root = (pass >= 2)
                .then_some((RootAltPick::Rot(RotSpec { rot: pick, ..spec }), &mut zones));
            let axioms = parted(
                &mapped,
                &slots,
                &heads,
                &plain,
                pick,
                None,
                Some(spec),
                root,
                true,
                &s,
            )
            .unwrap()
            .unwrap();
            for (lhs, rhs) in ["U", "V", "W"].into_iter().zip(choices) {
                let c = heads.iter().position(|h| h.lhs == [class(lhs)]).unwrap();
                let zone = plain.zone_of_clause[c].unwrap();
                assert!(axioms.contains(&K::SubClassOf(
                    and([C::Class(class(lhs)), guard(zone, false)]),
                    C::Class(class(rhs))
                )));
            }
            assert!(axioms.contains(&K::SubClassOf(
                and([dom_proxy(property), guard(z, false)]),
                C::Class(class("Q"))
            )));
            assert_eq!(
                axioms.contains(&K::SubClassOf(
                    and([dom_proxy(property), root_guard(z)]),
                    C::Class(class("P"))
                )),
                pass == 2
            );
        }
    }
}
