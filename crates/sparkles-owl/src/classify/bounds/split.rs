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
use super::*;
use std::collections::BTreeMap;

/// The most successors that a split at-most restriction allows.
const PARTS: u32 = 8;
/// The most slots of one bound, which have an axiom for each pair of them.
const SLOTS: usize = 1 << 8;
/// The most inclusions that a bound guards.
const GUARDED: usize = 1 << 8;
/// The split bounds of an ontology with a guarded union, each with its own order of the
/// classes that share unions.
pub(super) const COVERS: usize = 4;
/// The most conjuncts on the left of a counted definition and disjuncts of a union.
const CONJUNCTS: usize = 64;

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

/// The class of the elements that take the default guard of each guarded inclusion
/// from `lo` up to `hi`.
fn span(lo: usize, hi: usize) -> C {
    ours(format_args!("q{lo}-{hi}"))
}

/// The spans that hold `c` when `0..count` is halved down to single inclusions.
fn spans_of(c: usize, count: usize) -> Vec<(usize, usize)> {
    let (mut lo, mut hi) = (0, count);
    let mut out = Vec::new();
    loop {
        out.push((lo, hi));
        if hi - lo <= 1 {
            return out;
        }
        let mid = lo + (hi - lo) / 2;
        if c < mid {
            hi = mid;
        } else {
            lo = mid;
        }
    }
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
fn named(f: &Option<Box<C>>) -> Option<Class> {
    match f.as_deref() {
        None => Some(Class::thing()),
        Some(C::Class(k)) if k.as_str() != crate::vocab::OWL_NOTHING => Some(k.clone()),
        _ => None,
    }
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
    index: BTreeMap<(ObjectPropertyExpression, Class), u32>,
}

impl Slots {
    pub(super) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    fn of(&self, p: &ObjectPropertyExpression, f: &Option<Box<C>>) -> Option<(usize, u32)> {
        let class = named(f)?;
        let &a = self.index.get(&(p.clone(), class))?;
        Some((a as usize, self.list[a as usize].parts))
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
    fn more(&self) -> Option<C> {
        let most = self.most.filter(|&most| most < PARTS)?;
        Some(C::ObjectMinCardinality(
            most + 1,
            self.property.clone(),
            self.filler.clone(),
        ))
    }

    /// One successor at most, when the definition counts two or more.
    fn few(&self) -> Option<C> {
        (self.least == 2)
            .then(|| C::ObjectMaxCardinality(1, self.property.clone(), self.filler.clone()))
    }
}

/// Reads `l ⊑ r` as a counted definition, or `None` for an inclusion of another form.
fn counted<'a>(l: &'a C, r: &'a C) -> Option<Count<'a>> {
    let C::Class(head) = r else { return None };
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
            C::ObjectExactCardinality(n, ..) | C::ObjectMinCardinality(n, ..) if *n >= 2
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
    (count.more().is_some() || count.few().is_some()).then_some(count)
}

/// The disjuncts of a union of two or more named classes.
fn cover(r: &C) -> Option<Vec<&Class>> {
    let C::ObjectUnionOf(cs) = r else { return None };
    if !(2..=CONJUNCTS).contains(&cs.len()) {
        return None;
    }
    cs.iter()
        .map(|c| match c {
            C::Class(k)
                if !matches!(
                    k.as_str(),
                    crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                ) && !guarded::ours(k.as_str()) =>
            {
                Some(k)
            }
            _ => None,
        })
        .collect()
}

/// What the bound keeps of a guarded inclusion: a counted definition or an inclusion in
/// a union of named classes.
pub(super) struct Head {
    /// the classes whose elements satisfy the inclusion: the head of a counted
    /// definition, or the disjuncts of a union
    classes: Vec<Class>,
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
}

/// The named class conjuncts at the top level of an inclusion's left side.
fn named_conjuncts(l: &C) -> Vec<Class> {
    let mut out = Vec::new();
    let mut stack = vec![l];
    let mut steps = 0;
    while let Some(e) = stack.pop() {
        steps += 1;
        if steps > CONJUNCTS {
            break;
        }
        match e {
            C::ObjectIntersectionOf(cs) => stack.extend(cs.iter()),
            C::Class(k) if k.as_str() != crate::vocab::OWL_THING && !guarded::ours(k.as_str()) => {
                out.push(k.clone());
            }
            _ => {}
        }
    }
    out
}

impl Head {
    /// The disjunct of a union that the bound of `pick` takes: the first from a place
    /// that moves with the pick, counting up for an even pick and down for an odd one.
    /// Every union of classes that share unions then takes the first class in one
    /// order of them all, so a disjunct that an element was given is the disjunct of
    /// every other union that holds it and no class before it. When `shun` is given, a
    /// disjunct that the lower bound does not place below any shunned node is preferred.
    fn chosen(&self, pick: usize, shun: Option<(&Taxonomy, &Closure, &[u64])>) -> Option<&Class> {
        let key = |&(place, size): &(usize, usize)| {
            let size = size.max(1);
            let from = (pick / 2) * size / (COVERS / 2) % size;
            if pick.is_multiple_of(2) {
                (place + size - from) % size
            } else {
                (from + 2 * size - 1 - place) % size
            }
        };
        let shunned = |c: &Class| -> bool {
            let Some((tax, rows, bits)) = shun else {
                return false;
            };
            let Some(x) = tax.node_of(c) else {
                return false;
            };
            if x == rows.bottom as usize {
                return true;
            }
            let hit = |m: usize| bits.get(m / 64).is_some_and(|&w| w & (1 << (m % 64)) != 0);
            hit(x) || rows.above[x].iter().any(|&m| hit(m as usize))
        };
        let at = (0..self.places.len())
            .min_by_key(|&i| (shunned(&self.classes[i]), key(&self.places[i])))?;
        self.classes.get(at)
    }
}

/// The inclusions that an axiom between classes states, as an upper bound reads them.
fn inclusions(ax: &K) -> Option<Vec<(&C, &C)>> {
    match ax {
        K::SubClassOf(l, r) => Some(vec![(l, r)]),
        K::EquivalentClasses(cs) => {
            let mut out = Vec::new();
            let mut prev = cs.iter().next_back()?;
            for c in cs {
                out.push((prev, c));
                if cs.len() == 2 {
                    out.push((c, prev));
                    break;
                }
                prev = c;
            }
            Some(out)
        }
        _ => None,
    }
}

/// What the bound reads from the lower bound's taxonomy for one guarded inclusion.
struct Zone {
    /// the nodes below a head, sorted, whose classes need no guard
    below: Vec<u32>,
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

    /// The guard that the classes of a node take on a probe and where a restriction
    /// makes an element of them, when neither the lower bound nor an axiom gives it.
    fn guarded(&self, x: usize) -> Option<bool> {
        self.needs(x)
            .filter(|_| self.open.binary_search(&(x as u32)).is_ok())
    }

    /// The guard that an axiom places the classes of a node below.
    fn stated(&self, x: usize) -> Option<bool> {
        self.needs(x)
            .filter(|_| self.open.binary_search(&(x as u32)).is_err())
    }
}

/// What the bound reads from the lower bound's taxonomy: the classes that take a mark
/// from an axiom, and those that take it on a probe.
pub(super) struct Plain<'a> {
    tax: &'a Taxonomy,
    bottom: usize,
    /// whether each node is above the filler of a slot, so that its classes are not
    /// below `made`
    above: Vec<bool>,
    /// one for each guarded inclusion
    zones: Vec<Zone>,
    /// whether the classes of a node take the default guard of every guarded inclusion
    /// by an axiom
    quiet: Vec<bool>,
    /// whether the classes of a node have a probe
    probed: Vec<bool>,
    /// for each pair of slots, whether a later witness of the first takes the part of
    /// the same number in the second
    aligned: Vec<bool>,
}

impl Plain<'_> {
    /// The node of a class that the lower bound leaves satisfiable.
    fn node(&self, k: &Class) -> Option<usize> {
        self.tax.node_of(k).filter(|&n| n != self.bottom)
    }

    /// The classes that give an element the guard that `of` names for each guarded
    /// inclusion, `true` for one successor at most: a span for the inclusions whose
    /// default guard it takes, and the guard itself of any other.
    fn guards(&self, of: &dyn Fn(&Zone) -> Option<bool>, out: &mut Vec<C>) {
        let mut wants = vec![false; self.zones.len()];
        for (c, zone) in self.zones.iter().enumerate() {
            match of(zone) {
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
            self.guards(&|zone| zone.needs(x), out);
        }
    }

    /// Every mark, for an element of no known class.
    fn all(&self) -> Vec<C> {
        let mut marks = vec![made()];
        if !self.zones.is_empty() {
            marks.push(span(0, self.zones.len()));
        }
        marks
    }
}

/// A walk of the class expressions of an axiom with their polarities.
struct Walk<'a> {
    slots: &'a Slots,
    plain: Option<&'a Plain<'a>>,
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
    fn parts(&mut self, a: usize, n: u32, p: &ObjectPropertyExpression) -> C {
        self.changed = true;
        let f = self.slots.filler(a);
        and((1..=n).map(|k| {
            C::ObjectMaxCardinality(1, p.clone(), Some(Box::new(and([f.clone(), part(a, k)]))))
        }))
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
                Some((a, parts)) if pos && *n >= 2 => self.parts(a, parts, p),
                _ => C::ObjectMaxCardinality(*n, p.clone(), self.boxed(f, !pos, Self::split)?),
            },
            C::ObjectExactCardinality(n, p, f) => match self.slots.of(p, f) {
                Some((a, parts)) if pos && *n >= 2 => and([
                    C::ObjectMinCardinality(*n, p.clone(), f.clone()),
                    self.parts(a, parts, p),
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
        let marks = match &f {
            C::Class(k) if k.as_str() == crate::vocab::OWL_NOTHING => return f,
            C::Class(k) if k.as_str() == crate::vocab::OWL_THING => {
                self.changed = true;
                return probe(k);
            }
            C::Class(k) if !guarded::ours(k.as_str()) => match plain.tax.node_of(k) {
                // a class that the lower bound proved empty makes no element
                Some(x) if x == plain.bottom => return f,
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
                        && let Some(x) = plain.tax.node_of(k)
                    {
                        if x == plain.bottom {
                            return f;
                        }
                        nodes.push(x);
                    }
                }
                // a conjunct that takes every mark by an axiom is enough
                if nodes.iter().any(|&x| !plain.probed[x]) {
                    return f;
                }
                let mut marks = Vec::new();
                if nodes.iter().all(|&x| plain.above[x]) {
                    marks.push(made());
                }
                // a conjunct below a head or below a guard by an axiom is enough
                plain.guards(
                    &|zone| {
                        if nodes.iter().any(|&x| zone.guarded(x).is_none()) {
                            return None;
                        }
                        Some(if nodes.is_empty() {
                            zone.all_few
                        } else {
                            nodes.iter().any(|&x| zone.few(x))
                        })
                    },
                    &mut marks,
                );
                marks
            }
            _ => plain.all(),
        };
        if marks.is_empty() {
            return f;
        }
        self.changed = true;
        and(std::iter::once(f).chain(marks))
    }

    /// The witness of part `k` of slot `a` for an at-least restriction over `p`.
    fn witness(&self, a: usize, k: u32, p: &ObjectPropertyExpression) -> C {
        let slot = &self.slots.list[a];
        let mut cs = vec![
            C::Class(slot.filler.clone()),
            part(a, k),
            if k == 1 { made() } else { rest(a) },
        ];
        if let Some(plain) = self.plain {
            match plain.node(&slot.filler) {
                Some(x) if plain.quiet[x] => {}
                Some(x) => plain.guards(&|zone| zone.guarded(x), &mut cs),
                None if !plain.zones.is_empty() => cs.push(span(0, plain.zones.len())),
                None => {}
            }
        }
        C::ObjectSomeValuesFrom(p.clone(), Box::new(and(cs)))
    }

    /// The expression with every restriction that makes an element marked. `None` for
    /// an expression that the bound does not take, one with a universal or an at-most
    /// restriction in a negative position, and past the bound on nodes.
    fn mark(&mut self, e: &C, pos: bool) -> Option<C> {
        self.left = self.left.checked_sub(1)?;
        Some(match e {
            C::ObjectIntersectionOf(cs) => {
                C::ObjectIntersectionOf(self.each(cs, pos, Self::mark)?)
            }
            C::ObjectUnionOf(cs) => C::ObjectUnionOf(self.each(cs, pos, Self::mark)?),
            C::ObjectComplementOf(c) => C::ObjectComplementOf(Box::new(self.mark(c, !pos)?)),
            C::ObjectSomeValuesFrom(p, f) => {
                let f = self.mark(f, pos)?;
                let f = if pos { self.made(f) } else { f };
                C::ObjectSomeValuesFrom(p.clone(), Box::new(f))
            }
            C::ObjectAllValuesFrom(p, f) => {
                if !pos {
                    return None;
                }
                C::ObjectAllValuesFrom(p.clone(), Box::new(self.mark(f, pos)?))
            }
            C::ObjectMinCardinality(n, p, f) if pos && *n >= 1 => match self.slots.of(p, f) {
                Some((a, parts)) if (2..=parts).contains(n) => {
                    self.changed = true;
                    and((1..=*n).map(|k| self.witness(a, k, p)))
                }
                _ => {
                    let f = match f {
                        Some(f) => self.mark(f, pos)?,
                        None => thing(),
                    };
                    C::ObjectMinCardinality(*n, p.clone(), Some(Box::new(self.made(f))))
                }
            },
            C::ObjectMinCardinality(n, p, f) => {
                C::ObjectMinCardinality(*n, p.clone(), self.boxed(f, pos, Self::mark)?)
            }
            C::ObjectMaxCardinality(n, p, f) => {
                if !pos {
                    return None;
                }
                C::ObjectMaxCardinality(*n, p.clone(), self.boxed(f, false, Self::mark)?)
            }
            C::ObjectExactCardinality(n, p, f) => {
                if !pos {
                    return None;
                }
                let least = self.mark(&C::ObjectMinCardinality(*n, p.clone(), f.clone()), true)?;
                let most = self.mark(&C::ObjectMaxCardinality(*n, p.clone(), f.clone()), true)?;
                self.changed = true;
                and([least, most])
            }
            other => other.clone(),
        })
    }

    /// Notes each at-most restriction of two or more over a named filler in a positive
    /// position.
    fn collect(
        e: &C,
        pos: bool,
        left: &mut usize,
        found: &mut Vec<(ObjectPropertyExpression, Class, u32)>,
    ) -> Option<()> {
        *left = left.checked_sub(1)?;
        match e {
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                for c in cs {
                    Self::collect(c, pos, left, found)?;
                }
            }
            C::ObjectComplementOf(c) => Self::collect(c, !pos, left, found)?,
            C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
                Self::collect(f, pos, left, found)?
            }
            C::ObjectMinCardinality(_, _, Some(f)) => Self::collect(f, pos, left, found)?,
            C::ObjectMaxCardinality(n, p, f) | C::ObjectExactCardinality(n, p, f)
                if pos && (2..=PARTS).contains(n) && named(f).is_some() =>
            {
                if let Some(class) = named(f) {
                    found.push((p.clone(), class, *n));
                }
            }
            C::ObjectMaxCardinality(_, _, Some(f)) => Self::collect(f, !pos, left, found)?,
            _ => {}
        }
        Some(())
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

/// The slots of the axioms that are not Horn, each with the named classes that an axiom
/// places below one of its restrictions. `None` past the call's bounds.
pub(super) fn slots(triggers: &[&K], s: &Scratch<'_>) -> Result<Option<Slots>, Error> {
    let mut out = Slots::default();
    // each restriction found with the class that holds it, when the axiom names one
    let mut found: Vec<(ObjectPropertyExpression, Class, u32)> = Vec::new();
    let mut held: Vec<(usize, Option<&Class>)> = Vec::new();
    let mut none: Vec<K> = Vec::new();
    for &ax in triggers {
        found.clear();
        held.clear();
        let mut left = EXPR_NODES;
        let read = match inclusions(ax) {
            Some(read) => {
                let mut all = Some(());
                for (l, r) in read {
                    let before = found.len();
                    let holder = match l {
                        C::Class(k) => Some(k),
                        _ => None,
                    };
                    if Walk::collect(r, true, &mut left, &mut found).is_none() {
                        all = None;
                    }
                    held.push((found.len() - before, holder));
                    let before = found.len();
                    if Walk::collect(l, false, &mut left, &mut found).is_none() {
                        all = None;
                    }
                    held.push((found.len() - before, None));
                }
                all
            }
            None => {
                let read = rewritten(
                    ax,
                    &mut |e, pos| {
                        Walk::collect(e, pos, &mut left, &mut found)?;
                        Some(thing())
                    },
                    &mut none,
                );
                none.clear();
                held.push((found.len(), None));
                read
            }
        };
        if !s.spend(1 + EXPR_NODES - left)? {
            return Ok(None);
        }
        if read.is_none() {
            continue;
        }
        let mut holders = held
            .iter()
            .flat_map(|&(n, holder)| std::iter::repeat_n(holder, n));
        for (property, filler, n) in found.drain(..) {
            let holder = holders.next().flatten();
            let key = (property, filler);
            let a = match out.index.get(&key) {
                Some(&a) => a as usize,
                None => {
                    if out.list.len() >= SLOTS {
                        return Ok(None);
                    }
                    // the slot is held twice, by the list and by the index
                    s.grow(
                        2 * (key.1.as_str().len()
                            + key.0.named().as_str().len()
                            + size_of::<Slot>()),
                    )?;
                    let a = out.list.len();
                    s.push(
                        &mut out.list,
                        Slot {
                            property: key.0.clone(),
                            filler: key.1.clone(),
                            parts: n,
                            holders: Vec::new(),
                            open: false,
                        },
                    )?;
                    out.index.insert(key, a as u32);
                    a
                }
            };
            let slot = &mut out.list[a];
            slot.parts = slot.parts.min(n);
            match holder {
                Some(holder) => {
                    s.grow(holder.as_str().len())?;
                    s.push(&mut slot.holders, holder.clone())?;
                }
                None => slot.open = true,
            }
        }
    }
    Ok(Some(out))
}

/// Whether a guarded inclusion is one in a union.
pub(super) fn covers(heads: &[Head]) -> bool {
    heads.iter().any(|head| head.counted.is_none())
}

/// The guarded inclusions among the axioms that are not Horn, in the order that
/// [`parted`] meets them. `None` past the call's bound on rows.
pub(super) fn heads(triggers: &[&K], s: &Scratch<'_>) -> Result<Option<Vec<Head>>, Error> {
    let mut out = Vec::new();
    for &ax in triggers {
        if !s.spend(1)? {
            return Ok(None);
        }
        let Some(read) = inclusions(ax) else { continue };
        for (l, r) in read {
            if out.len() >= GUARDED {
                break;
            }
            let head = if let Some(count) = counted(l, r) {
                Head {
                    classes: vec![count.head.clone()],
                    lhs: Vec::new(),
                    counted: Some((count.property.clone(), named(count.filler))),
                    more: count.more().is_some(),
                    few: count.few().is_some(),
                    places: Vec::new(),
                }
            } else if let Some(classes) = cover(r) {
                Head {
                    classes: classes.into_iter().cloned().collect(),
                    lhs: named_conjuncts(l),
                    counted: None,
                    more: true,
                    few: false,
                    places: Vec::new(),
                }
            } else {
                continue;
            };
            s.grow(
                head.classes
                    .iter()
                    .chain(&head.lhs)
                    .map(|k| k.as_str().len() + size_of::<Class>())
                    .sum(),
            )?;
            s.push(&mut out, head)?;
        }
    }
    // The classes that share a union, through any number of unions, in one order.
    let mut names: Vec<Class> = Vec::new();
    for head in out.iter().filter(|head| head.counted.is_none()) {
        for class in &head.classes {
            s.grow(class.as_str().len())?;
            s.push(&mut names, class.clone())?;
        }
    }
    sort(&mut names, s.limits)?;
    names.dedup();
    let at = |k: &Class| names.binary_search(k).unwrap_or(0);
    s.grow(names.len() * 3 * size_of::<usize>())?;
    let mut group: Vec<usize> = (0..names.len()).collect();
    fn find(group: &mut [usize], mut x: usize) -> usize {
        while group[x] != x {
            group[x] = group[group[x]];
            x = group[x];
        }
        x
    }
    for head in out.iter().filter(|head| head.counted.is_none()) {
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
    for head in out.iter_mut().filter(|head| head.counted.is_none()) {
        let mut mine = Vec::with_capacity(head.classes.len());
        for class in &head.classes {
            let x = at(class);
            let root = find(&mut group, x);
            mine.push((place[x], size[root]));
        }
        head.places = mine;
    }
    Ok(Some(out))
}

/// The axioms that are not Horn with each at-most restriction of a slot split into the
/// slot's parts and each of the first `guards` guarded inclusions under its guards, for
/// an upper bound's rewrite to strengthen the rest. `None` past the call's bounds.
pub(super) fn parted(
    triggers: &[&K],
    slots: &Slots,
    heads: &[Head],
    plain: &Plain<'_>,
    pick: usize,
    shun: Option<(&Taxonomy, &Closure, &[u64])>,
    s: &Scratch<'_>,
) -> Result<Option<Vec<K>>, Error> {
    let mut out = Vec::new();
    let mut done = Vec::new();
    let mut clause = 0usize;
    let guards = heads.len();
    // an inclusion under its guard, and under each span of its default guard
    let under =
        |clause: usize, few: bool, left: &[C], more: Option<C>, right: &C, done: &mut Vec<K>| {
            let mut all = vec![guard(clause, few)];
            if plain.zones[clause].all_few == few {
                all.extend(
                    spans_of(clause, guards)
                        .into_iter()
                        .map(|(lo, hi)| span(lo, hi)),
                );
            }
            for g in all {
                let with = left.iter().cloned().chain([g]).chain(more.clone());
                done.push(K::SubClassOf(and(with), right.clone()));
            }
        };
    for &ax in triggers {
        let mut walk = Walk {
            slots,
            plain: None,
            left: EXPR_NODES,
            changed: false,
        };
        done.clear();
        let read = match inclusions(ax) {
            Some(read) => {
                let mut all = Some(());
                for (l, r) in read {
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
                        if let Some(more) = count.more() {
                            let some = C::ObjectSomeValuesFrom(
                                count.property.clone(),
                                count.filler.clone().unwrap_or_else(|| Box::new(thing())),
                            );
                            under(clause, false, &left, Some(some), &more, &mut done);
                        }
                        if let Some(few) = count.few() {
                            under(clause, true, &left, None, &few, &mut done);
                        }
                        clause += 1;
                        continue;
                    }
                    let Some(l) = walk.split(l, false) else {
                        all = None;
                        continue;
                    };
                    if clause < guards && cover(r).is_some() {
                        // an element of the guard takes the disjunct of the bound's pick
                        walk.changed = true;
                        match heads[clause].chosen(pick, shun) {
                            Some(class) => {
                                let right = C::Class(class.clone());
                                under(clause, false, &[l], None, &right, &mut done);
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
        };
        if !s.spend(1 + EXPR_NODES - walk.left)? || read.is_none() {
            return Ok(None);
        }
        if !walk.changed {
            keep(&mut out, ax.clone(), s)?;
            continue;
        }
        for k in done.drain(..) {
            keep(&mut out, k, s)?;
        }
    }
    Ok(Some(out))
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
        if x != bottom && seen[x] != stamp {
            seen[x] = stamp;
            stack.push(x as u32);
        }
    }
    while let Some(x) = stack.pop() {
        if !s.spend(1 + kids[x as usize].len())? {
            return Ok(None);
        }
        s.push(&mut out, x)?;
        for &k in &kids[x as usize] {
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

/// Reads from the lower bound's taxonomy and rows which classes take the marks of the
/// slots and of the guarded inclusions `heads` from an axiom. `None` past the call's
/// bound on rows.
pub(super) fn plain<'a>(
    slots: &Slots,
    heads: &[Head],
    tax: &'a Taxonomy,
    rows: &Closure,
    s: &Scratch<'_>,
) -> Result<Option<Plain<'a>>, Error> {
    let n = tax.nodes().len();
    if n >= u32::MAX as usize / 2 {
        return Ok(None);
    }
    let slot_count = slots.list.len();
    s.grow(n * (3 + size_of::<u32>() + size_of::<Vec<u32>>()) + slot_count * slot_count)?;
    let (top, bottom) = (rows.top as usize, rows.bottom as usize);
    let node = |k: &Class| tax.node_of(k).filter(|&x| x != bottom);
    // the nodes above a node, itself among them
    let up = |x: usize| std::iter::once(x).chain(rows.above[x].iter().map(|&m| m as usize));
    let mut above = vec![false; n];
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
    // A later witness of a slot can enter a disjunct of a guarded union whose left side
    // it may hold. That disjunct must not state `made` by an axiom, or the witness takes
    // both part one and its own later part.
    if !slots.list.is_empty() {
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
    let mut seen = vec![0u32; n];
    let mut stamp = 0u32;
    let mut quiet = vec![true; n];
    let mut probed = above.clone();
    let mut zones: Vec<Zone> = Vec::new();
    for head in heads {
        // the nodes below a head
        let from: Vec<usize> = head.classes.iter().filter_map(node).collect();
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
        }
        let few = if all_few {
            Vec::new()
        } else {
            stamp += 1;
            let Some(few) = descendants(&holders, &kids, bottom, &mut seen, stamp, s)? else {
                return Ok(None);
            };
            few
        };
        // A class above a node below a head, or above one that takes the other guard,
        // takes no guard by an axiom.
        let mut open: Vec<u32> = Vec::new();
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
        open.dedup();
        for &x in below.iter().chain(&few).chain(&open) {
            quiet[x as usize] = false;
        }
        for &x in &open {
            probed[x as usize] |= below.binary_search(&x).is_err();
        }
        s.push(
            &mut zones,
            Zone {
                below,
                few,
                all_few,
                open,
            },
        )?;
    }
    let mut aligned = vec![false; slot_count * slot_count];
    for (a, one) in slots.list.iter().enumerate() {
        for (b, other) in slots.list.iter().enumerate() {
            if a == b || one.property != other.property {
                continue;
            }
            if !s.spend(1)? {
                return Ok(None);
            }
            let (Some(x), Some(y)) = (node(&one.filler), node(&other.filler)) else {
                continue;
            };
            // the fillers are one above the other, or both below the filler of a third
            // slot over the property, whose two successors are theirs
            let (x, y) = (x as u32, y as u32);
            aligned[a * slot_count + b] = rows.has(x, y)
                || rows.has(y, x)
                || slots.list.iter().any(|third| {
                    third.property == one.property
                        && node(&third.filler)
                            .is_some_and(|z| rows.has(x, z as u32) && rows.has(y, z as u32))
                });
        }
    }
    Ok(Some(Plain {
        tax,
        bottom,
        above,
        zones,
        quiet,
        probed,
        aligned,
    }))
}

/// The axioms of a split bound.
pub(super) struct Marked<'a> {
    /// the caller's axioms that the bound keeps as they are
    pub(super) kept: Vec<&'a K>,
    pub(super) owned: Vec<K>,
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
    individuals: &[&NamedIndividual],
    types: &[u64],
    nameless: &[&Individual],
    s: &Scratch<'_>,
) -> Result<Option<Marked<'a>>, Error> {
    let mut kept: Vec<&'a K> = Vec::new();
    let mut owned: Vec<K> = Vec::new();
    let mut done = Vec::new();
    for ax in base.iter().copied().chain(picked.iter()) {
        let mut walk = Walk {
            slots,
            plain: Some(plain),
            left: EXPR_NODES,
            changed: false,
        };
        done.clear();
        let read = rewritten(ax, &mut |e, pos| walk.mark(e, pos), &mut done);
        if !s.spend(1 + EXPR_NODES - walk.left)? || read.is_none() {
            return Ok(None);
        }
        if !walk.changed {
            s.push(&mut kept, ax)?;
            continue;
        }
        for k in done.drain(..) {
            if !dl::is_horn_polled(&k, &mut || poll(s.limits))? {
                return Ok(None);
            }
            keep(&mut owned, k, s)?;
        }
    }
    let n = slots.list.len();
    for (a, slot) in slots.list.iter().enumerate() {
        let filler = slots.filler(a);
        below(&mut owned, and([filler.clone(), made()]), part(a, 1), s)?;
        if n > 1 {
            below(&mut owned, and([filler.clone(), first(a)]), part(a, 1), s)?;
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
                        and([filler.clone(), part(b, k)]),
                        part(a, k.min(slot.parts)),
                        s,
                    )?;
                }
            } else {
                below(&mut owned, rest(b), first(a), s)?;
            }
        }
        let mut parts: Vec<C> = (1..=slot.parts).map(|k| part(a, k)).collect();
        parts.sort();
        keep(
            &mut owned,
            K::DisjointClasses(Multiset::from_sorted_vec(parts)),
            s,
        )?;
    }
    let count = plain.zones.len();
    // The probe of `owl:Thing` takes every mark. Each named class that the lower bound
    // leaves satisfiable takes each mark from an axiom, from the lower bound or on a
    // probe.
    let top = probe(&Class::thing());
    for mark in plain.all() {
        below(&mut owned, top.clone(), mark, s)?;
    }
    let mut marks = Vec::new();
    let mut stated = Vec::new();
    for (x, node) in plain.tax.nodes().iter().enumerate() {
        if x == plain.bottom {
            continue;
        }
        marks.clear();
        stated.clear();
        if plain.probed[x] {
            if !s.spend(count)? {
                return Ok(None);
            }
            plain.marks(x, &mut marks);
        }
        if !plain.above[x] {
            stated.push(made());
        }
        if count > 0 && plain.quiet[x] {
            stated.push(span(0, count));
        } else {
            if !s.spend(count)? {
                return Ok(None);
            }
            plain.guards(&|zone| zone.stated(x), &mut stated);
        }
        for class in &node.classes {
            if !s.spend(1 + stated.len() + marks.len())? {
                return Ok(None);
            }
            if guarded::ours(class.as_str()) || class.as_str() == crate::vocab::OWL_THING {
                continue;
            }
            let this = C::Class(class.clone());
            for mark in &stated {
                below(&mut owned, this.clone(), mark.clone(), s)?;
            }
            if plain.probed[x] {
                let probe = probe(class);
                below(&mut owned, probe.clone(), this, s)?;
                for mark in &marks {
                    below(&mut owned, probe.clone(), mark.clone(), s)?;
                }
            }
        }
    }
    // an individual takes a guard of each guarded inclusion unless the lower bound
    // proves it in a head
    let mut next = 0;
    for (i, &name) in individuals.iter().enumerate() {
        let name = Individual::Named(name.clone());
        keep(&mut owned, K::ClassAssertion(made(), name.clone()), s)?;
        let from = next;
        while types.get(next).is_some_and(|&p| p >> 32 == i as u64) {
            next += 1;
        }
        let nodes = || {
            types[from..next]
                .iter()
                .map(|&p| (p & u32::MAX as u64) as usize)
        };
        if !s.spend(1 + count * (1 + next - from))? {
            return Ok(None);
        }
        marks.clear();
        plain.guards(
            &|zone| (!nodes().any(|x| zone.below(x))).then(|| nodes().any(|x| zone.few(x))),
            &mut marks,
        );
        for mark in marks.drain(..) {
            keep(&mut owned, K::ClassAssertion(mark, name.clone()), s)?;
        }
    }
    // an individual without a name stands for some element, which takes every mark
    for &i in nameless {
        if !s.spend(1)? {
            return Ok(None);
        }
        for mark in plain.all() {
            keep(&mut owned, K::ClassAssertion(mark, i.clone()), s)?;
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
    for (h1, n, p, a) in &least {
        let Some(x) = node(a) else { continue };
        if a.as_str() == crate::vocab::OWL_THING {
            continue;
        }
        for (h2, m, q, f) in &most {
            if !s.spend(1)? {
                return Ok(None);
            }
            if n != m || p != q || a == f {
                continue;
            }
            let above = f.as_str() == crate::vocab::OWL_THING
                || node(f).is_some_and(|y| closed.has(x as u32, y as u32));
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
