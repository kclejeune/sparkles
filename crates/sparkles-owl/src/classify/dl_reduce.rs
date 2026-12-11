//! The reductions of item 805 (F24, "Nominals in the disjunctive rules"): a rooted run
//! takes keys over object properties and the universal property by rewriting the axioms
//! before anything reads them.
//!
//! The universal property `owl:topObjectProperty` becomes a fresh property `U` that is
//! symmetric and transitive, with `⊤ ⊑ ∃U.{h}` for a fresh individual `h`, so that every
//! element reaches `h` and back and `U` relates every pair of elements. An inclusion or a
//! chain whose superproperty is the universal property, and a symmetry, transitivity or
//! reflexivity of it, hold of every ontology and are dropped. A domain or range of the
//! property holds of every element, and a number restriction, functionality, asymmetry,
//! irreflexivity or disjointness of it has no replacement, which leaves the ontology to the
//! run without the reductions.
//! An axiom ∃U.D ⊑ N makes D empty if N is bottom or a nominal smaller than
//! a set of individuals the ontology asserts are pairwise different.
//!
//! An object key holds of named subjects with shared named values. Its subjects are the
//! `n` original named individuals, or the `s` canonical members of one named enumeration
//! that bounds the key class (item 1227). The values always range over all `n` names.
//!
//! The pair encoding anchors each match to two named subjects. It marks a match per
//! property when both subjects share a value denoted by one of the names, then joins
//! those marks to force equality. It emits `m(s−1) + (mn+1)s(s−1)/2` class inclusions
//! for `m` object properties.
//!
//! The factored encoding of item 1522 gives each key a fresh class `N` that marks every
//! original named individual. For each subject `b` and key property `r_j`,
//! `{b} ⊓ C ⊑ ∀r_j.V_jb` marks the values of `b` when it belongs to `C`. The axiom
//! `N ⊓ C ⊓ ⋂_j ∃r_j.(N ⊓ V_jb) ⊑ {b}` then identifies each named instance of `C` that
//! shares a named value with `b` for every property. Each property can have a different
//! witness. A model of the original ontology extends to these axioms by taking `N` to be
//! exactly the denotations of the original named individuals and each `V_jb` to be the
//! values forced by the corresponding universal restriction. The generated axioms entail
//! the original key, using the bound to name the second instance when there is one. For
//! at least two subjects the factored encoding uses `n + s(m + 1)` class inclusions.
//!
//! Item 1545 chooses the encoding per key before any key is emitted. Every key takes the
//! pair encoding when the pair encodings of all keys fit the axiom limit. Otherwise keys
//! move to the factored encoding in order of the inclusions that the move saves, largest
//! first and equal savings by the key axiom's structural order, until the total fits. A
//! key with several bounds takes the one with the fewest canonical subjects. It counts
//! each candidate's subjects before it collects the subject lists of the fewest, so the
//! selection's temporary memory does not depend on the order of the bounds.
//! Tests can force an encoding for comparison.
//!
//! Every fresh name has the IRI prefix [`PREFIX`], and an ontology that names anything with
//! it is left to the run without the reductions. The run hides the classes among them from
//! the taxonomy, a partial answer and a description, and the hub individual from a
//! description's instances. The axioms the rewriting makes stand for the original axioms in
//! the run's report.

pub(super) mod individuals;
mod projection;
pub(super) use projection::trigger as projection_trigger;

use super::dl;
use super::dtcheck::value::{self, DVal};
use super::index::Gap;
use super::{Error, Excluded, ScratchBudget};
use crate::model::*;
use crate::vocab;
use rustc_hash::FxHasher;
pub(crate) use sparkles_budget::sizes::{btree_map_bytes, btree_set_bytes};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

/// The IRI prefix of the names that the reductions make up.
pub const PREFIX: &str = "urn:sparkles:internal:";

/// The [`Gap::Partial`] reason used when a key's bounding axiom was not fully used.
pub(super) const KEY_BOUND_PARTIAL: &str =
    "the axiom bounding this key's subjects was not fully used";
const U_IRI: &str = "urn:sparkles:internal:u";
const HUB_IRI: &str = "urn:sparkles:internal:hub";
const KEY_LINK_IRI: &str = "urn:sparkles:internal:data-key-link";

/// The most axioms that the keys' reductions make, whatever the memory budget.
const KEY_AXIOMS: usize = 1 << 17;

/// Upper bound on retained `(scc, key_column)` reachability pairs in [`build_key_targets`].
const KEY_REACH_PAIRS_CAP: usize = KEY_AXIOMS * 4;

/// Upper bound on reverse-graph edge/node visits in [`build_key_targets`].
const KEY_REACH_VISITS_CAP: usize = KEY_AXIOMS * 16;

/// Upper bound on total `(value, key_column)` and holder distribution steps in
/// [`build_key_columns`], bounding fanout when a subproperty reaches many key SCCs.
const KEY_VALUE_DIST_WORK_CAP: usize = KEY_AXIOMS * 16;

/// The bytes of memory budget that one reduction axiom may take.
const AXIOM_BYTES: usize = 2048;

/// Cooperative polling cadence inside wide axioms, signature scans, retargeting, and key
/// expansion.
const POLL_WORK: usize = if cfg!(test) { 64 } else { 1024 };

/// Outcome of item 805 reduction planning.
pub enum Plan {
    /// No reduction is needed, or the ontology is structurally ineligible or Horn-only.
    NotNeeded,
    /// Reduction was needed and structurally eligible, but declined by key/memory budget.
    /// A data key whose values fall outside the supported fragment of item 1385, such as a
    /// literal that does not parse or a restriction of the wrong polarity, declines here too.
    Declined,
    /// Reduction succeeded and produced rewritten axioms.
    Ready(Reduction),
}

/// The axioms of a rewritten ontology.
pub struct Reduction {
    /// the axioms that the rewriting makes, each standing for the original axiom at the
    /// same place of `origin`
    pub axioms: Vec<AxiomKind>,
    pub origin: Vec<usize>,
    /// the original axioms that the rewriting replaces or drops
    pub replaced: Vec<bool>,
    /// the generated hub individual if this reduction introduced `owl:topObjectProperty`
    /// via `⊤ ⊑ ∃U.{hub}`, identifying the generated hub by provenance rather than prefix
    pub hub: Option<NamedIndividual>,
    /// The rewrite needs the rooted datatype checker attempt.
    pub data: bool,
    /// Accept a class-query projection only after the entire reduced input was taken.
    pub(super) projection: bool,
    /// A restricted key's original index and the original axiom that bounds its subjects.
    key_bounds: BTreeMap<usize, usize>,
    /// accumulated heap bytes owned inside `self.axioms` elements (strings, `BTreeSet`s,
    /// `Box`ed expressions, and chain vectors), excluding `self.axioms`'s own `Vec` buffer
    axiom_heap_bytes: usize,
}

impl Reduction {
    /// Retained heap bytes of this reduction's containers, AST payloads, and hub IRI.
    pub fn retained_bytes(&self) -> usize {
        self.axioms
            .capacity()
            .saturating_mul(std::mem::size_of::<AxiomKind>())
            .saturating_add(self.axiom_heap_bytes)
            .saturating_add(
                self.origin
                    .capacity()
                    .saturating_mul(std::mem::size_of::<usize>()),
            )
            .saturating_add(self.replaced.capacity())
            .saturating_add(btree_map_bytes::<usize, usize>(self.key_bounds.len()))
            .saturating_add(self.hub.as_ref().map_or(0, |h| h.as_str().len()))
    }

    /// The number of axiom references that [`Reduction::all`] will collect.
    pub fn all_len(&self, axioms: &[&AxiomKind]) -> usize {
        let kept = self.replaced.iter().filter(|r| !**r).count();
        debug_assert_eq!(self.replaced.len(), axioms.len());
        kept.saturating_add(self.axioms.len())
    }

    /// The axioms of the rewritten ontology.
    pub fn all<'a>(&'a self, axioms: &[&'a AxiomKind]) -> Vec<&'a AxiomKind> {
        let mut all: Vec<&AxiomKind> = Vec::with_capacity(self.all_len(axioms));
        all.extend(
            axioms
                .iter()
                .zip(&self.replaced)
                .filter(|(_, r)| !**r)
                .map(|(k, _)| *k),
        );
        all.extend(self.axioms.iter());
        all
    }

    /// Restores the original axioms in a sorted report. A rewritten axiom can stand
    /// for several originals, and is also kept when it was stated unchanged.
    /// Returns whether the report excluded or partially used any rewritten axiom.
    pub fn restore(
        &self,
        axioms: &[&AxiomKind],
        excluded: &mut Vec<Excluded>,
        admit: &mut impl FnMut(usize) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        use std::mem::size_of;

        let report = excluded.as_slice();
        let start = |k: &AxiomKind| report.partition_point(|e| e.axiom < *k);
        let reported = |k: &AxiomKind| report.get(start(k)).is_some_and(|e| e.axiom == *k);
        if excluded.is_empty() {
            return Ok(false);
        }
        let matches = self.axioms.iter().filter(|k| reported(k)).count();
        if matches == 0
            && !self
                .key_bounds
                .values()
                .any(|&bound| !self.replaced[bound] && reported(axioms[bound]))
        {
            return Ok(false);
        }

        let scratch = btree_map_bytes::<usize, [usize; 2]>(matches.min(axioms.len()))
            .saturating_add(excluded.len().saturating_mul(size_of::<bool>()));
        admit(scratch)?;
        let mut dropped = vec![false; excluded.len()];
        let mut first = BTreeMap::new();
        let range = |k: &AxiomKind| start(k)..report.partition_point(|e| e.axiom <= *k);
        for (k, &origin) in self.axioms.iter().zip(&self.origin) {
            let entries = range(k);
            if entries.is_empty() {
                continue;
            }
            let first = first.entry(origin).or_insert([usize::MAX; 2]);
            for i in entries {
                dropped[i] = true;
                // The first sorted exclusion of each kind supplies the original's gap.
                let kind = usize::from(matches!(excluded[i].gap, Gap::Partial(_)));
                first[kind] = first[kind].min(i);
            }
        }
        for (k, replaced) in axioms.iter().zip(&self.replaced) {
            if !*replaced {
                dropped[range(k)].fill(false);
            }
        }
        let restored = || {
            let key_gaps = self.key_bounds.iter().filter_map(|(&key, &bound)| {
                if first.contains_key(&key) {
                    return None;
                }
                let missing = first.contains_key(&bound)
                    || (!self.replaced[bound] && reported(axioms[bound]));
                static GAP: Gap = Gap::Partial(KEY_BOUND_PARTIAL);
                missing.then_some((axioms[key], &GAP))
            });
            first
                .iter()
                .flat_map(|(&origin, indices)| {
                    indices
                        .iter()
                        .filter_map(move |&i| report.get(i).map(|e| (axioms[origin], &e.gap)))
                })
                .chain(key_gaps)
        };
        let (entries, bytes) = restored().fold(
            (dropped.iter().filter(|&&drop| !drop).count(), 0usize),
            |(entries, bytes), (k, gap)| {
                let text = match gap {
                    Gap::Outside { rule, message } => rule.len().saturating_add(message.len()),
                    Gap::Partial(_) => 0,
                };
                (
                    entries + 1,
                    bytes
                        .saturating_add(axiom_retained_heap_bytes(k))
                        .saturating_add(text),
                )
            },
        );
        admit(
            scratch
                .saturating_add(entries.saturating_mul(size_of::<Excluded>()))
                .saturating_add(bytes),
        )?;
        let mut out = Vec::with_capacity(entries);
        out.extend(restored().map(|(axiom, gap)| Excluded {
            axiom: axiom.clone(),
            gap: gap.clone(),
        }));
        out.extend(
            excluded
                .drain(..)
                .zip(dropped)
                .filter_map(|(e, drop)| (!drop).then_some(e)),
        );
        out.sort_unstable();
        out.dedup();
        *excluded = out;
        Ok(true)
    }

    /// Which original axioms stand for a rewritten chain or are a chain as stated.
    pub fn chain_origins<'a>(
        &'a self,
        axioms: &'a [&'a AxiomKind],
        is_chain: impl Fn(&AxiomKind) -> bool + Copy + 'a,
    ) -> impl Iterator<Item = usize> + Clone + 'a {
        self.axioms
            .iter()
            .zip(&self.origin)
            .filter_map(move |(k, &i)| is_chain(k).then_some(i))
            .chain(
                axioms
                    .iter()
                    .zip(&self.replaced)
                    .enumerate()
                    .filter_map(move |(i, (k, &replaced))| (!replaced && is_chain(k)).then_some(i)),
            )
    }

    /// What the original axioms outside OWL 2 EL need, for the run's statistics, with the
    /// report of the axioms the run left out.
    /// Original chains outside OWL 2 EL for their ranges alone are determined from the
    /// original axioms with the ordinary range check and counted as Horn.
    pub(super) fn outside_el<B: super::ScratchBudget>(
        axioms: &[&AxiomKind],
        excluded: &[Excluded],
        budget: &mut B,
    ) -> Result<dl::OutsideEl, super::Error> {
        let mut work = super::ScopedScratch::new(budget);
        work.poll()?;
        let mut out = dl::OutsideEl::default();
        let mut seen: super::polled::PolledSet<'_, AxiomKind> = super::polled::PolledSet::new();
        let mut chains: Vec<&AxiomKind> = Vec::new();
        let mut is_outside_bits: Vec<u64> = Vec::new();
        let bit_words = axioms.len().div_ceil(64);
        if bit_words > 0 {
            super::vec_reserve(&mut is_outside_bits, bit_words, &mut work)?;
            is_outside_bits.resize(bit_words, 0);
        }
        let mut steps = 0usize;
        for (i, &k) in axioms.iter().enumerate() {
            if i.is_multiple_of(B::POLL_EVERY) {
                work.poll()?;
            }
            if super::logical(k) && super::el_breaks_polled(k, &work)? {
                is_outside_bits[i / 64] |= 1u64 << (i % 64);
                if seen.insert_polled(k, &mut steps, &mut work)? {
                    #[cfg(test)]
                    super::admission_test::hit(super::admission_test::Point::OutsideElBeforeShape);
                    out.add(dl::shape_polled(k, B::POLL_EVERY, &mut || work.poll())?);
                }
            } else if matches!(
                k,
                AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(_), _)
            ) && !super::index::top_inclusion(k)
            {
                super::vec_reserve(&mut chains, 1, &mut work)?;
                chains.push(k);
            }
        }
        if !chains.is_empty() {
            let missing = super::check_chain_ranges(
                axioms,
                |i, _| (is_outside_bits[i / 64] >> (i % 64)) & 1 != 0,
                &chains,
                false,
                &mut work,
            )?;
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::OutsideElBeforeDropBits);
            let bits_bytes = super::vec_bytes(&is_outside_bits);
            drop(is_outside_bits);
            work.release(bits_bytes);
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::OutsideElAfterDropBits);
            let missing_bytes = super::vec_bytes(&missing);
            for (i, (&k, miss)) in chains.iter().zip(missing.iter()).enumerate() {
                if i.is_multiple_of(B::POLL_EVERY) {
                    work.poll()?;
                }
                if miss.is_some() && seen.insert_polled(k, &mut steps, &mut work)? {
                    out.horn += 1;
                }
            }
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::OutsideElBeforeDropMissing);
            drop(missing);
            work.release(missing_bytes);
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::OutsideElAfterDropMissing);
        } else {
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::OutsideElBeforeDropBits);
            let bits_bytes = super::vec_bytes(&is_outside_bits);
            drop(is_outside_bits);
            work.release(bits_bytes);
            #[cfg(test)]
            super::admission_test::hit(super::admission_test::Point::OutsideElAfterDropBits);
        }
        #[cfg(test)]
        super::admission_test::hit(super::admission_test::Point::OutsideElBeforeDropChains);
        let chains_bytes = super::vec_bytes(&chains);
        drop(chains);
        work.release(chains_bytes);
        #[cfg(test)]
        super::admission_test::hit(super::admission_test::Point::OutsideElAfterDropChains);
        let mut left: super::polled::PolledSet<'_, AxiomKind> = super::polled::PolledSet::new();
        for (i, e) in excluded.iter().enumerate() {
            if i.is_multiple_of(B::POLL_EVERY) {
                work.poll()?;
            }
            if matches!(e.gap, Gap::Outside { .. })
                && seen.contains_polled(&e.axiom, &mut steps, &work)?
            {
                left.insert_polled(&e.axiom, &mut steps, &mut work)?;
            }
        }
        work.poll()?;
        out.taken = seen.len() - left.len();
        Ok(out)
    }
}

fn is_top(p: &ObjectPropertyExpression) -> bool {
    p.named().as_str() == vocab::OWL_TOP_OBJECT_PROPERTY
}

/// The universal existential is empty or covers the domain. An upper bound on
/// the size of its superclass below the domain's lower bound forces the former.
fn too_small_for_domain(c: &ClassExpression, min_domain: usize) -> bool {
    match c {
        ClassExpression::Class(class) => class.as_str() == vocab::OWL_NOTHING,
        ClassExpression::ObjectOneOf(individuals) => individuals.len() < min_domain,
        _ => false,
    }
}

fn u() -> ObjectProperty {
    ObjectProperty::new(U_IRI)
}

fn hub() -> Individual {
    Individual::named(HUB_IRI)
}

fn exact_k_class(keys: usize, len: usize) -> Class {
    use std::fmt::Write;
    let mut s = String::with_capacity(len);
    let _ = write!(&mut s, "{PREFIX}k{keys}");
    debug_assert_eq!(s.capacity(), len);
    Class::new(s)
}

fn exact_v_class(k: usize, j: usize, b: usize, len: usize) -> Class {
    use std::fmt::Write;
    let mut s = String::with_capacity(len);
    let _ = write!(&mut s, "{PREFIX}v{k}-{j}-{b}");
    debug_assert_eq!(s.capacity(), len);
    Class::new(s)
}

fn exact_n_class(k: usize, len: usize) -> Class {
    use std::fmt::Write;
    let mut s = String::with_capacity(len);
    let _ = write!(&mut s, "{PREFIX}n{k}");
    debug_assert_eq!(s.capacity(), len);
    Class::new(s)
}

fn exact_m_class(k: usize, j: usize, a: usize, b: usize, len: usize) -> Class {
    use std::fmt::Write;
    let mut s = String::with_capacity(len);
    let _ = write!(&mut s, "{PREFIX}m{k}-{j}-{a}-{b}");
    debug_assert_eq!(s.capacity(), len);
    Class::new(s)
}

struct Poller<'a, E, F: FnMut() -> Result<(), E>, const REDUCTION: bool = true> {
    steps: usize,
    poll: &'a mut F,
}

impl<E, F: FnMut() -> Result<(), E>, const REDUCTION: bool> Poller<'_, E, F, REDUCTION> {
    #[inline]
    fn tick(&mut self) -> Result<(), E> {
        if !REDUCTION {
            return (self.poll)();
        }
        let s = self.steps;
        self.steps = self.steps.wrapping_add(1);
        if s.is_multiple_of(POLL_WORK) {
            (self.poll)()?;
        }
        Ok(())
    }
}

fn ce_has_top_polled<E, F: FnMut() -> Result<(), E>>(
    c: &ClassExpression,
    poller: &mut Poller<'_, E, F>,
) -> Result<bool, E> {
    use ClassExpression as C;
    poller.tick()?;
    match c {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for elem in cs {
                if ce_has_top_polled(elem, poller)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        C::ObjectComplementOf(f) => ce_has_top_polled(f, poller),
        C::ObjectSomeValuesFrom(p, f) | C::ObjectAllValuesFrom(p, f) => {
            Ok(is_top(p) || ce_has_top_polled(f, poller)?)
        }
        C::ObjectHasValue(p, _) | C::ObjectHasSelf(p) => Ok(is_top(p)),
        C::ObjectMinCardinality(_, p, f)
        | C::ObjectMaxCardinality(_, p, f)
        | C::ObjectExactCardinality(_, p, f) => {
            if is_top(p) {
                return Ok(true);
            }
            match f {
                Some(inner) => ce_has_top_polled(inner, poller),
                None => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

fn ax_has_top_polled<E, F: FnMut() -> Result<(), E>>(
    k: &AxiomKind,
    poller: &mut Poller<'_, E, F>,
) -> Result<bool, E> {
    use AxiomKind as K;
    poller.tick()?;
    match k {
        K::SubClassOf(a, b) => Ok(ce_has_top_polled(a, poller)? || ce_has_top_polled(b, poller)?),
        K::EquivalentClasses(_) | K::DisjointClasses(_) | K::DisjointUnion(..) => {
            let (mut set, mut multiset);
            let cs: &mut dyn Iterator<Item = &ClassExpression> = match k {
                K::EquivalentClasses(cs) => {
                    set = cs.iter();
                    &mut set
                }
                K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
                    multiset = cs.iter();
                    &mut multiset
                }
                _ => unreachable!(),
            };
            for c in cs {
                if ce_has_top_polled(c, poller)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::ClassAssertion(c, _) => ce_has_top_polled(c, poller),
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
            Ok(is_top(p) || ce_has_top_polled(c, poller)?)
        }
        K::SubObjectPropertyOf(s, p) => {
            if is_top(p) {
                return Ok(true);
            }
            match s {
                SubObjectPropertyExpression::Expression(q) => Ok(is_top(q)),
                SubObjectPropertyExpression::Chain(qs) => {
                    for q in qs {
                        poller.tick()?;
                        if is_top(q) {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                }
            }
        }
        K::EquivalentObjectProperties(ps) => {
            for p in ps {
                poller.tick()?;
                if is_top(p) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::DisjointObjectProperties(ps) => {
            for p in ps {
                poller.tick()?;
                if is_top(p) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        K::InverseObjectProperties(p, q) => Ok(is_top(p) || is_top(q)),
        K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p)
        | K::ReflexiveObjectProperty(p)
        | K::IrreflexiveObjectProperty(p)
        | K::SymmetricObjectProperty(p)
        | K::AsymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p) => Ok(is_top(p)),
        K::ObjectPropertyAssertion(p, ..) | K::NegativeObjectPropertyAssertion(p, ..) => {
            Ok(is_top(p))
        }
        K::HasKey(c, ops, _) => {
            if ce_has_top_polled(c, poller)? {
                return Ok(true);
            }
            for p in ops {
                poller.tick()?;
                if is_top(p) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// The state of a rewriting: whether the fresh property `U` is in use.
#[derive(Default)]
struct Cx {
    used: bool,
}

impl Cx {
    fn ope(&mut self, p: &ObjectPropertyExpression) -> ObjectPropertyExpression {
        if !is_top(p) {
            return p.clone();
        }
        self.used = true;
        match p {
            ObjectPropertyExpression::Property(_) => ObjectPropertyExpression::Property(u()),
            ObjectPropertyExpression::InverseOf(_) => ObjectPropertyExpression::InverseOf(u()),
        }
    }

    fn ces_polled<E, F: FnMut() -> Result<(), E>>(
        &mut self,
        cs: &BTreeSet<ClassExpression>,
        poller: &mut Poller<'_, E, F>,
    ) -> Result<Result<BTreeSet<ClassExpression>, ()>, E> {
        let mut out = BTreeSet::new();
        for c in cs {
            let Ok(d) = self.ce_polled(c, poller)? else {
                return Ok(Err(()));
            };
            out.insert(d);
        }
        Ok(Ok(out))
    }

    fn dr_clone_polled<E, F: FnMut() -> Result<(), E>, const REDUCTION: bool>(
        r: &DataRange,
        poller: &mut Poller<'_, E, F, REDUCTION>,
    ) -> Result<DataRange, E> {
        poller.tick()?;
        Ok(match r {
            DataRange::Datatype(d) => DataRange::Datatype(d.clone()),
            DataRange::IntersectionOf(rs) => {
                let mut out = BTreeSet::new();
                for elem in rs {
                    out.insert(Self::dr_clone_polled(elem, poller)?);
                }
                DataRange::IntersectionOf(out)
            }
            DataRange::UnionOf(rs) => {
                let mut out = BTreeSet::new();
                for elem in rs {
                    out.insert(Self::dr_clone_polled(elem, poller)?);
                }
                DataRange::UnionOf(out)
            }
            DataRange::ComplementOf(inner) => {
                DataRange::ComplementOf(Box::new(Self::dr_clone_polled(inner, poller)?))
            }
            DataRange::OneOf(ls) => {
                let mut out = BTreeSet::new();
                for l in ls {
                    poller.tick()?;
                    out.insert(l.clone());
                }
                DataRange::OneOf(out)
            }
            DataRange::DatatypeRestriction(d, fs) => {
                let mut out = BTreeSet::new();
                for f in fs {
                    poller.tick()?;
                    out.insert(f.clone());
                }
                DataRange::DatatypeRestriction(d.clone(), out)
            }
        })
    }

    fn ce_polled<E, F: FnMut() -> Result<(), E>>(
        &mut self,
        c: &ClassExpression,
        poller: &mut Poller<'_, E, F>,
    ) -> Result<Result<ClassExpression, ()>, E> {
        use ClassExpression as C;
        poller.tick()?;
        Ok(Ok(match c {
            C::Class(cl) => C::Class(cl.clone()),
            C::ObjectIntersectionOf(cs) => {
                let Ok(set) = self.ces_polled(cs, poller)? else {
                    return Ok(Err(()));
                };
                C::ObjectIntersectionOf(set)
            }
            C::ObjectUnionOf(cs) => {
                let Ok(set) = self.ces_polled(cs, poller)? else {
                    return Ok(Err(()));
                };
                C::ObjectUnionOf(set)
            }
            C::ObjectComplementOf(f) => {
                let Ok(inner) = self.ce_polled(f, poller)? else {
                    return Ok(Err(()));
                };
                C::ObjectComplementOf(Box::new(inner))
            }
            C::ObjectOneOf(is) => {
                let mut out = BTreeSet::new();
                #[cfg(test)]
                let mut probed = false;
                for (copied, i) in is.iter().enumerate() {
                    #[cfg(test)]
                    if copied == 16 {
                        super::admission_test::merge_phase_retarget();
                        probed = true;
                    }
                    #[cfg(not(test))]
                    let _ = copied;
                    poller.tick()?;
                    out.insert(i.clone());
                }
                #[cfg(test)]
                if probed {
                    super::admission_test::merge_phase_retarget_done();
                }
                C::ObjectOneOf(out)
            }
            C::ObjectSomeValuesFrom(p, f) => {
                let Ok(inner) = self.ce_polled(f, poller)? else {
                    return Ok(Err(()));
                };
                C::ObjectSomeValuesFrom(self.ope(p), Box::new(inner))
            }
            C::ObjectAllValuesFrom(p, f) => {
                let Ok(inner) = self.ce_polled(f, poller)? else {
                    return Ok(Err(()));
                };
                C::ObjectAllValuesFrom(self.ope(p), Box::new(inner))
            }
            // Every element reaches the denotation of i through the universal property.
            C::ObjectHasValue(p, _) if is_top(p) => C::Class(Class::thing()),
            C::ObjectHasValue(p, i) => C::ObjectHasValue(self.ope(p), i.clone()),
            C::ObjectHasSelf(p) if is_top(p) => return Ok(Err(())),
            C::ObjectHasSelf(p) => C::ObjectHasSelf(p.clone()),
            // at least none is every element, and at least one is an existential
            C::ObjectMinCardinality(0, p, _) if is_top(p) => C::Class(Class::thing()),
            C::ObjectMinCardinality(1, p, f) if is_top(p) => {
                let inner = match f {
                    Some(f) => {
                        let Ok(inner) = self.ce_polled(f, poller)? else {
                            return Ok(Err(()));
                        };
                        inner
                    }
                    None => C::Class(Class::thing()),
                };
                C::ObjectSomeValuesFrom(self.ope(p), Box::new(inner))
            }
            C::ObjectMinCardinality(_, p, _) if is_top(p) => return Ok(Err(())),
            C::ObjectMinCardinality(n, p, f) => {
                let inner = match f {
                    Some(f) => {
                        let Ok(inner) = self.ce_polled(f, poller)? else {
                            return Ok(Err(()));
                        };
                        Some(Box::new(inner))
                    }
                    None => None,
                };
                C::ObjectMinCardinality(*n, p.clone(), inner)
            }
            C::ObjectMaxCardinality(_, p, _) | C::ObjectExactCardinality(_, p, _) if is_top(p) => {
                return Ok(Err(()));
            }
            C::ObjectMaxCardinality(n, p, f) => {
                let inner = match f {
                    Some(f) => {
                        let Ok(inner) = self.ce_polled(f, poller)? else {
                            return Ok(Err(()));
                        };
                        Some(Box::new(inner))
                    }
                    None => None,
                };
                C::ObjectMaxCardinality(*n, p.clone(), inner)
            }
            C::ObjectExactCardinality(n, p, f) => {
                let inner = match f {
                    Some(f) => {
                        let Ok(inner) = self.ce_polled(f, poller)? else {
                            return Ok(Err(()));
                        };
                        Some(Box::new(inner))
                    }
                    None => None,
                };
                C::ObjectExactCardinality(*n, p.clone(), inner)
            }
            C::DataSomeValuesFrom(ps, r) => {
                let mut out_ps = Vec::with_capacity(ps.len());
                for p in ps {
                    poller.tick()?;
                    out_ps.push(p.clone());
                }
                C::DataSomeValuesFrom(out_ps, Self::dr_clone_polled(r, poller)?)
            }
            C::DataAllValuesFrom(ps, r) => {
                let mut out_ps = Vec::with_capacity(ps.len());
                for p in ps {
                    poller.tick()?;
                    out_ps.push(p.clone());
                }
                C::DataAllValuesFrom(out_ps, Self::dr_clone_polled(r, poller)?)
            }
            C::DataHasValue(p, l) => C::DataHasValue(p.clone(), l.clone()),
            C::DataMinCardinality(n, p, r) => C::DataMinCardinality(
                *n,
                p.clone(),
                match r {
                    Some(r) => Some(Self::dr_clone_polled(r, poller)?),
                    None => None,
                },
            ),
            C::DataMaxCardinality(n, p, r) => C::DataMaxCardinality(
                *n,
                p.clone(),
                match r {
                    Some(r) => Some(Self::dr_clone_polled(r, poller)?),
                    None => None,
                },
            ),
            C::DataExactCardinality(n, p, r) => C::DataExactCardinality(
                *n,
                p.clone(),
                match r {
                    Some(r) => Some(Self::dr_clone_polled(r, poller)?),
                    None => None,
                },
            ),
        }))
    }
}

#[inline]
fn dec_len(mut n: usize) -> usize {
    let mut d = 1usize;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

#[inline]
fn btree_set_1<T: Ord>(a: T) -> BTreeSet<T> {
    let mut s = BTreeSet::new();
    s.insert(a);
    s
}

#[inline]
fn btree_set_2<T: Ord>(a: T, b: T) -> BTreeSet<T> {
    let mut s = BTreeSet::new();
    s.insert(a);
    s.insert(b);
    s
}

#[inline]
pub(super) fn ind_retained_bytes(i: &Individual) -> usize {
    match i {
        Individual::Named(n) => n.as_str().len(),
        Individual::Anonymous(a) => a.0.capacity(),
    }
}

#[inline]
pub(super) fn lit_retained_bytes(l: &Literal) -> usize {
    l.value()
        .len()
        .saturating_add(l.datatype().len())
        .saturating_add(l.language().map_or(0, str::len))
}

pub(super) fn dr_retained_bytes(r: &DataRange) -> usize {
    dr_retained_bytes_poll(r, &mut |_| Ok::<(), std::convert::Infallible>(()))
        .unwrap_or_else(|e| match e {})
}

pub(super) fn dr_retained_bytes_poll<E>(
    r: &DataRange,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<usize, E> {
    tick(1)?;
    Ok(match r {
        DataRange::Datatype(d) => d.as_str().len(),
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
            let mut sum = btree_set_bytes::<DataRange>(rs.len());
            for elem in rs {
                sum = sum.saturating_add(dr_retained_bytes_poll(elem, tick)?);
            }
            sum
        }
        DataRange::ComplementOf(inner) => {
            std::mem::size_of::<DataRange>().saturating_add(dr_retained_bytes_poll(inner, tick)?)
        }
        DataRange::OneOf(ls) => {
            let mut sum = btree_set_bytes::<Literal>(ls.len());
            for l in ls {
                tick(1)?;
                sum = sum.saturating_add(lit_retained_bytes(l));
            }
            sum
        }
        DataRange::DatatypeRestriction(d, fs) => {
            let mut sum = d
                .as_str()
                .len()
                .saturating_add(btree_set_bytes::<FacetRestriction>(fs.len()));
            for f in fs {
                tick(1)?;
                sum = sum.saturating_add(
                    f.facet
                        .as_str()
                        .len()
                        .saturating_add(lit_retained_bytes(&f.value)),
                );
            }
            sum
        }
    })
}

pub(crate) fn ce_retained_bytes(c: &ClassExpression) -> usize {
    ce_retained_bytes_poll(c, &mut |_| Ok::<(), std::convert::Infallible>(()))
        .unwrap_or_else(|e| match e {})
}

pub(crate) fn ce_retained_bytes_poll<E>(
    c: &ClassExpression,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<usize, E> {
    use ClassExpression as C;
    tick(1)?;
    Ok(match c {
        C::Class(cl) => cl.as_str().len(),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            let mut sum = btree_set_bytes::<ClassExpression>(cs.len());
            for elem in cs {
                sum = sum.saturating_add(ce_retained_bytes_poll(elem, tick)?);
            }
            sum
        }
        C::ObjectComplementOf(f) => {
            std::mem::size_of::<ClassExpression>().saturating_add(ce_retained_bytes_poll(f, tick)?)
        }
        C::ObjectOneOf(is) => {
            let mut sum = btree_set_bytes::<Individual>(is.len());
            for i in is {
                tick(1)?;
                sum = sum.saturating_add(ind_retained_bytes(i));
            }
            sum
        }
        C::ObjectSomeValuesFrom(p, f) | C::ObjectAllValuesFrom(p, f) => p
            .named()
            .as_str()
            .len()
            .saturating_add(std::mem::size_of::<ClassExpression>())
            .saturating_add(ce_retained_bytes_poll(f, tick)?),
        C::ObjectHasValue(p, i) => p
            .named()
            .as_str()
            .len()
            .saturating_add(ind_retained_bytes(i)),
        C::ObjectHasSelf(p) => p.named().as_str().len(),
        C::ObjectMinCardinality(_, p, f)
        | C::ObjectMaxCardinality(_, p, f)
        | C::ObjectExactCardinality(_, p, f) => {
            let inner = match f.as_deref() {
                Some(inner) => std::mem::size_of::<ClassExpression>()
                    .saturating_add(ce_retained_bytes_poll(inner, tick)?),
                None => 0,
            };
            p.named().as_str().len().saturating_add(inner)
        }
        C::DataSomeValuesFrom(ps, r) | C::DataAllValuesFrom(ps, r) => {
            let mut sum = ps
                .capacity()
                .saturating_mul(std::mem::size_of::<DataProperty>());
            for p in ps {
                tick(1)?;
                sum = sum.saturating_add(p.as_str().len());
            }
            sum.saturating_add(dr_retained_bytes_poll(r, tick)?)
        }
        C::DataHasValue(p, l) => p.as_str().len().saturating_add(lit_retained_bytes(l)),
        C::DataMinCardinality(_, p, r)
        | C::DataMaxCardinality(_, p, r)
        | C::DataExactCardinality(_, p, r) => {
            let inner = match r.as_ref() {
                Some(dr) => dr_retained_bytes_poll(dr, tick)?,
                None => 0,
            };
            p.as_str().len().saturating_add(inner)
        }
    })
}

pub(crate) fn axiom_retained_heap_bytes(k: &AxiomKind) -> usize {
    axiom_retained_heap_bytes_poll(k, &mut |_| Ok::<(), std::convert::Infallible>(()))
        .unwrap_or_else(|e| match e {})
}

/// Cooperatively polled variant of [`axiom_retained_heap_bytes`], ticking `tick` across
/// AST nodes and collection elements.
pub(crate) fn axiom_retained_heap_bytes_poll<E>(
    k: &AxiomKind,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<usize, E> {
    use AxiomKind as K;
    tick(1)?;
    Ok(match k {
        K::Declaration(e) => e.iri().as_str().len(),
        K::SubClassOf(a, b) => {
            ce_retained_bytes_poll(a, tick)?.saturating_add(ce_retained_bytes_poll(b, tick)?)
        }
        K::EquivalentClasses(cs) => {
            let mut sum = btree_set_bytes::<ClassExpression>(cs.len());
            for c in cs {
                sum = sum.saturating_add(ce_retained_bytes_poll(c, tick)?);
            }
            sum
        }
        K::DisjointClasses(cs) => {
            let mut sum = cs
                .capacity()
                .saturating_mul(std::mem::size_of::<ClassExpression>());
            for c in cs {
                sum = sum.saturating_add(ce_retained_bytes_poll(c, tick)?);
            }
            sum
        }
        K::DisjointUnion(c, cs) => {
            let mut sum = c.as_str().len().saturating_add(
                cs.capacity()
                    .saturating_mul(std::mem::size_of::<ClassExpression>()),
            );
            for elem in cs {
                sum = sum.saturating_add(ce_retained_bytes_poll(elem, tick)?);
            }
            sum
        }
        K::SubObjectPropertyOf(s, sup) => sup.named().as_str().len().saturating_add(match s {
            SubObjectPropertyExpression::Expression(p) => p.named().as_str().len(),
            SubObjectPropertyExpression::Chain(ps) => {
                let mut sum = ps
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ObjectPropertyExpression>());
                for p in ps {
                    tick(1)?;
                    sum = sum.saturating_add(p.named().as_str().len());
                }
                sum
            }
        }),
        K::EquivalentObjectProperties(ps) => {
            let mut sum = btree_set_bytes::<ObjectPropertyExpression>(ps.len());
            for p in ps {
                tick(1)?;
                sum = sum.saturating_add(p.named().as_str().len());
            }
            sum
        }
        K::DisjointObjectProperties(ps) => {
            let mut sum = ps
                .capacity()
                .saturating_mul(std::mem::size_of::<ObjectPropertyExpression>());
            for p in ps {
                tick(1)?;
                sum = sum.saturating_add(p.named().as_str().len());
            }
            sum
        }
        K::InverseObjectProperties(a, b) => a
            .named()
            .as_str()
            .len()
            .saturating_add(b.named().as_str().len()),
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => p
            .named()
            .as_str()
            .len()
            .saturating_add(ce_retained_bytes_poll(c, tick)?),
        K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p)
        | K::ReflexiveObjectProperty(p)
        | K::IrreflexiveObjectProperty(p)
        | K::SymmetricObjectProperty(p)
        | K::AsymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p) => p.named().as_str().len(),
        K::SubDataPropertyOf(a, b) => a.as_str().len().saturating_add(b.as_str().len()),
        K::EquivalentDataProperties(ps) => {
            let mut sum = btree_set_bytes::<DataProperty>(ps.len());
            for p in ps {
                tick(1)?;
                sum = sum.saturating_add(p.as_str().len());
            }
            sum
        }
        K::DisjointDataProperties(ps) => {
            let mut sum = ps
                .capacity()
                .saturating_mul(std::mem::size_of::<DataProperty>());
            for p in ps {
                tick(1)?;
                sum = sum.saturating_add(p.as_str().len());
            }
            sum
        }
        K::DataPropertyDomain(p, c) => p
            .as_str()
            .len()
            .saturating_add(ce_retained_bytes_poll(c, tick)?),
        K::DataPropertyRange(p, r) => p
            .as_str()
            .len()
            .saturating_add(dr_retained_bytes_poll(r, tick)?),
        K::FunctionalDataProperty(p) => p.as_str().len(),
        K::DatatypeDefinition(d, r) => d
            .as_str()
            .len()
            .saturating_add(dr_retained_bytes_poll(r, tick)?),
        K::HasKey(c, ops, dps) => {
            let mut sum = ce_retained_bytes_poll(c, tick)?
                .saturating_add(btree_set_bytes::<ObjectPropertyExpression>(ops.len()));
            for p in ops {
                tick(1)?;
                sum = sum.saturating_add(p.named().as_str().len());
            }
            sum = sum.saturating_add(btree_set_bytes::<DataProperty>(dps.len()));
            for p in dps {
                tick(1)?;
                sum = sum.saturating_add(p.as_str().len());
            }
            sum
        }
        K::SameIndividual(is) => {
            let mut sum = btree_set_bytes::<Individual>(is.len());
            for i in is {
                tick(1)?;
                sum = sum.saturating_add(ind_retained_bytes(i));
            }
            sum
        }
        K::DifferentIndividuals(is) => {
            let mut sum = is
                .capacity()
                .saturating_mul(std::mem::size_of::<Individual>());
            for i in is {
                tick(1)?;
                sum = sum.saturating_add(ind_retained_bytes(i));
            }
            sum
        }
        K::ClassAssertion(c, i) => {
            ce_retained_bytes_poll(c, tick)?.saturating_add(ind_retained_bytes(i))
        }
        K::ObjectPropertyAssertion(p, a, b) | K::NegativeObjectPropertyAssertion(p, a, b) => p
            .named()
            .as_str()
            .len()
            .saturating_add(ind_retained_bytes(a))
            .saturating_add(ind_retained_bytes(b)),
        K::DataPropertyAssertion(p, a, l) | K::NegativeDataPropertyAssertion(p, a, l) => p
            .as_str()
            .len()
            .saturating_add(ind_retained_bytes(a))
            .saturating_add(lit_retained_bytes(l)),
        K::AnnotationAssertion(p, s, v) => p
            .as_str()
            .len()
            .saturating_add(match s {
                AnnotationSubject::Iri(i) => i.as_str().len(),
                AnnotationSubject::Anonymous(a) => a.0.capacity(),
            })
            .saturating_add(match v {
                AnnotationValue::Iri(i) => i.as_str().len(),
                AnnotationValue::Literal(l) => lit_retained_bytes(l),
                AnnotationValue::Anonymous(a) => a.0.capacity(),
            }),
        K::SubAnnotationPropertyOf(a, b) => a.as_str().len().saturating_add(b.as_str().len()),
        K::AnnotationPropertyDomain(p, d) | K::AnnotationPropertyRange(p, d) => {
            p.as_str().len().saturating_add(d.as_str().len())
        }
        K::DlSafeRule(rule) => {
            let iarg_bytes = |a: &SwrlIArg| match a {
                SwrlIArg::Variable(v) => v.as_str().len(),
                SwrlIArg::Individual(i) => ind_retained_bytes(i),
            };
            let darg_bytes = |a: &SwrlDArg| match a {
                SwrlDArg::Variable(v) => v.as_str().len(),
                SwrlDArg::Literal(l) => lit_retained_bytes(l),
            };
            let mut total = (rule.body.capacity() + rule.head.capacity())
                .saturating_mul(std::mem::size_of::<SwrlAtom>());
            for atom in rule.body.iter().chain(rule.head.iter()) {
                tick(1)?;
                let n = match atom {
                    SwrlAtom::ClassAtom(c, a) => {
                        ce_retained_bytes_poll(c, tick)?.saturating_add(iarg_bytes(a))
                    }
                    SwrlAtom::DataRangeAtom(r, a) => {
                        dr_retained_bytes_poll(r, tick)?.saturating_add(darg_bytes(a))
                    }
                    SwrlAtom::ObjectPropertyAtom(p, a1, a2) => p
                        .named()
                        .as_str()
                        .len()
                        .saturating_add(iarg_bytes(a1))
                        .saturating_add(iarg_bytes(a2)),
                    SwrlAtom::DataPropertyAtom(p, a1, a2) => p
                        .as_str()
                        .len()
                        .saturating_add(iarg_bytes(a1))
                        .saturating_add(darg_bytes(a2)),
                    SwrlAtom::BuiltInAtom(bi, args) => {
                        let mut b = bi.as_str().len().saturating_add(
                            args.capacity()
                                .saturating_mul(std::mem::size_of::<SwrlDArg>()),
                        );
                        for a in args {
                            tick(1)?;
                            b = b.saturating_add(darg_bytes(a));
                        }
                        b
                    }
                    SwrlAtom::SameIndividualAtom(a1, a2)
                    | SwrlAtom::DifferentIndividualsAtom(a1, a2) => {
                        iarg_bytes(a1).saturating_add(iarg_bytes(a2))
                    }
                };
                total = total.saturating_add(n);
            }
            total
        }
    })
}

#[inline]
fn ope_rewritten_bytes(p: &ObjectPropertyExpression) -> usize {
    if is_top(p) {
        PREFIX.len() + 1
    } else {
        p.named().as_str().len()
    }
}

fn estimate_dr_polled<E, F: FnMut() -> Result<(), E>>(
    r: &DataRange,
    poller: &mut Poller<'_, E, F>,
) -> Result<usize, E> {
    poller.tick()?;
    Ok(match r {
        DataRange::Datatype(d) => d.as_str().len(),
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
            let mut sum = btree_set_bytes::<DataRange>(rs.len());
            for elem in rs {
                sum = sum.saturating_add(estimate_dr_polled(elem, poller)?);
            }
            sum
        }
        DataRange::ComplementOf(inner) => {
            std::mem::size_of::<DataRange>().saturating_add(estimate_dr_polled(inner, poller)?)
        }
        DataRange::OneOf(ls) => {
            let mut sum = btree_set_bytes::<Literal>(ls.len());
            for l in ls {
                poller.tick()?;
                sum = sum.saturating_add(lit_retained_bytes(l));
            }
            sum
        }
        DataRange::DatatypeRestriction(d, fs) => {
            let mut sum = d
                .as_str()
                .len()
                .saturating_add(btree_set_bytes::<FacetRestriction>(fs.len()));
            for f in fs {
                poller.tick()?;
                sum = sum.saturating_add(
                    f.facet
                        .as_str()
                        .len()
                        .saturating_add(lit_retained_bytes(&f.value)),
                );
            }
            sum
        }
    })
}

/// Allocation-free, cooperatively polled eligibility check and rewritten heap-byte upper
/// bound for `Cx::ce_polled(c)`. Returns `Ok(Err(()))` when `c` cannot be retargeted.
fn estimate_ce_polled<E, F: FnMut() -> Result<(), E>>(
    c: &ClassExpression,
    poller: &mut Poller<'_, E, F>,
) -> Result<Result<usize, ()>, E> {
    use ClassExpression as C;
    poller.tick()?;
    Ok(Ok(match c {
        C::Class(cl) => cl.as_str().len(),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            let mut sum = btree_set_bytes::<ClassExpression>(cs.len());
            for elem in cs {
                let Ok(h) = estimate_ce_polled(elem, poller)? else {
                    return Ok(Err(()));
                };
                sum = sum.saturating_add(h);
            }
            sum
        }
        C::ObjectComplementOf(f) => {
            let Ok(h) = estimate_ce_polled(f, poller)? else {
                return Ok(Err(()));
            };
            std::mem::size_of::<ClassExpression>().saturating_add(h)
        }
        C::ObjectOneOf(is) => {
            let mut sum = btree_set_bytes::<Individual>(is.len());
            for i in is {
                poller.tick()?;
                sum = sum.saturating_add(ind_retained_bytes(i));
            }
            sum
        }
        C::ObjectSomeValuesFrom(p, f) | C::ObjectAllValuesFrom(p, f) => {
            let Ok(h) = estimate_ce_polled(f, poller)? else {
                return Ok(Err(()));
            };
            ope_rewritten_bytes(p)
                .saturating_add(std::mem::size_of::<ClassExpression>())
                .saturating_add(h)
        }
        C::ObjectHasValue(p, _) if is_top(p) => vocab::OWL_THING.len(),
        C::ObjectHasValue(p, i) => ope_rewritten_bytes(p).saturating_add(ind_retained_bytes(i)),
        C::ObjectHasSelf(p) if is_top(p) => return Ok(Err(())),
        C::ObjectHasSelf(p) => p.named().as_str().len(),
        C::ObjectMinCardinality(0, p, _) if is_top(p) => vocab::OWL_THING.len(),
        C::ObjectMinCardinality(1, p, f) if is_top(p) => {
            let inner = match f {
                Some(inner) => {
                    let Ok(h) = estimate_ce_polled(inner, poller)? else {
                        return Ok(Err(()));
                    };
                    h
                }
                None => vocab::OWL_THING.len(),
            };
            (PREFIX.len() + 1)
                .saturating_add(std::mem::size_of::<ClassExpression>())
                .saturating_add(inner)
        }
        C::ObjectMinCardinality(_, p, _) if is_top(p) => return Ok(Err(())),
        C::ObjectMaxCardinality(_, p, _) | C::ObjectExactCardinality(_, p, _) if is_top(p) => {
            return Ok(Err(()));
        }
        C::ObjectMinCardinality(_, p, f)
        | C::ObjectMaxCardinality(_, p, f)
        | C::ObjectExactCardinality(_, p, f) => {
            let inner = match f {
                Some(inner) => {
                    let Ok(h) = estimate_ce_polled(inner, poller)? else {
                        return Ok(Err(()));
                    };
                    std::mem::size_of::<ClassExpression>().saturating_add(h)
                }
                None => 0,
            };
            p.named().as_str().len().saturating_add(inner)
        }
        C::DataSomeValuesFrom(ps, r) | C::DataAllValuesFrom(ps, r) => {
            let mut sum = ps.len().saturating_mul(std::mem::size_of::<DataProperty>());
            for p in ps {
                poller.tick()?;
                sum = sum.saturating_add(p.as_str().len());
            }
            sum.saturating_add(estimate_dr_polled(r, poller)?)
        }
        C::DataHasValue(p, l) => p.as_str().len().saturating_add(lit_retained_bytes(l)),
        C::DataMinCardinality(_, p, r)
        | C::DataMaxCardinality(_, p, r)
        | C::DataExactCardinality(_, p, r) => {
            let r_bytes = match r {
                Some(r) => estimate_dr_polled(r, poller)?,
                None => 0,
            };
            p.as_str().len().saturating_add(r_bytes)
        }
    }))
}

/// Allocation-free, cooperatively polled eligibility check for retargeting `k`.
fn retarget_eligible_polled<E, F: FnMut() -> Result<(), E>>(
    k: &AxiomKind,
    poller: &mut Poller<'_, E, F>,
) -> Result<bool, E> {
    use AxiomKind as K;
    poller.tick()?;
    Ok(match k {
        K::SubClassOf(a, b) => {
            estimate_ce_polled(a, poller)?.is_ok() && estimate_ce_polled(b, poller)?.is_ok()
        }
        K::EquivalentClasses(_) | K::DisjointClasses(_) | K::DisjointUnion(..) => {
            let (mut set, mut multiset);
            let cs: &mut dyn Iterator<Item = &ClassExpression> = match k {
                K::EquivalentClasses(cs) => {
                    set = cs.iter();
                    &mut set
                }
                K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
                    multiset = cs.iter();
                    &mut multiset
                }
                _ => unreachable!(),
            };
            for c in cs {
                if estimate_ce_polled(c, poller)?.is_err() {
                    return Ok(false);
                }
            }
            true
        }
        K::ClassAssertion(c, _) | K::ObjectPropertyDomain(_, c) | K::ObjectPropertyRange(_, c) => {
            estimate_ce_polled(c, poller)?.is_ok()
        }
        K::SubObjectPropertyOf(s, sup) => {
            if !is_top(sup)
                && let SubObjectPropertyExpression::Chain(ps) = s
            {
                for _ in ps {
                    poller.tick()?;
                }
            }
            true
        }
        K::EquivalentObjectProperties(ps) => {
            for _ in ps {
                poller.tick()?;
            }
            true
        }
        K::InverseObjectProperties(p, q) => is_top(p) || is_top(q),
        K::SymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p)
        | K::ReflexiveObjectProperty(p)
        | K::ObjectPropertyAssertion(p, ..)
            if is_top(p) =>
        {
            true
        }
        K::NegativeObjectPropertyAssertion(..) => true,
        _ => false,
    })
}

struct PlanBudget<'a, F: FnMut(usize) -> bool> {
    live_base: usize,
    held: usize,
    admit: &'a mut F,
}

impl<F: FnMut(usize) -> bool> PlanBudget<'_, F> {
    fn try_temp(&mut self, extra: usize) -> bool {
        let Some(peak) = self
            .live_base
            .checked_add(self.held)
            .and_then(|b| b.checked_add(extra))
        else {
            return false;
        };
        (self.admit)(peak)
    }

    fn try_add(&mut self, bytes: usize) -> bool {
        let Some(next) = self.held.checked_add(bytes) else {
            return false;
        };
        let Some(peak) = self.live_base.checked_add(next) else {
            return false;
        };
        if !(self.admit)(peak) {
            return false;
        }
        self.held = next;
        true
    }

    fn release(&mut self, bytes: usize) {
        self.held = self.held.saturating_sub(bytes);
    }
}

/// Pre-admits an axiom's new heap bytes (`ax_heap - preheld`) and any `out.axioms` /
/// `out.origin` vector growth BEFORE running `make`. `preheld` is the portion of
/// `ax_heap` already accounted in `budget.held` and transferred by move into `out`.
fn push_axiom_polled<E, F: FnMut(usize) -> bool>(
    out: &mut Reduction,
    budget: &mut PlanBudget<'_, F>,
    origin_i: usize,
    ax_heap: usize,
    preheld: usize,
    make: impl FnOnce() -> Result<AxiomKind, E>,
) -> Result<bool, E> {
    let ax_grow = if out.axioms.len() == out.axioms.capacity() {
        let Some(new_cap) =
            super::dl_clause::next_vec_cap(out.axioms.capacity(), std::mem::size_of::<AxiomKind>())
        else {
            return Ok(false);
        };
        let Some(bytes) = new_cap.checked_mul(std::mem::size_of::<AxiomKind>()) else {
            return Ok(false);
        };
        bytes
    } else {
        0
    };
    let orig_grow = if out.origin.len() == out.origin.capacity() {
        let Some(new_cap) =
            super::dl_clause::next_vec_cap(out.origin.capacity(), std::mem::size_of::<usize>())
        else {
            return Ok(false);
        };
        let Some(bytes) = new_cap.checked_mul(std::mem::size_of::<usize>()) else {
            return Ok(false);
        };
        bytes
    } else {
        0
    };
    let extra_ax = ax_heap.saturating_sub(preheld);
    let Some(peak_add) = extra_ax
        .checked_add(ax_grow)
        .and_then(|b| b.checked_add(orig_grow))
    else {
        return Ok(false);
    };
    if !budget.try_temp(peak_add) {
        return Ok(false);
    }
    let ax = make()?;
    let old_ax_cap = out.axioms.capacity();
    let old_orig_cap = out.origin.capacity();
    out.axioms.push(ax);
    out.origin.push(origin_i);
    let ax_delta = out
        .axioms
        .capacity()
        .saturating_sub(old_ax_cap)
        .saturating_mul(std::mem::size_of::<AxiomKind>());
    let orig_delta = out
        .origin
        .capacity()
        .saturating_sub(old_orig_cap)
        .saturating_mul(std::mem::size_of::<usize>());
    budget.held = budget
        .held
        .saturating_add(extra_ax)
        .saturating_add(ax_delta)
        .saturating_add(orig_delta);
    out.axiom_heap_bytes = out.axiom_heap_bytes.saturating_add(ax_heap);
    Ok(true)
}

/// Allocation-free, cooperatively polled structural hash of a `DataRange`, consistent
/// with `eq_dr_polled` (and `PartialEq`).
fn hash_dr_into_polled<E, F: FnMut() -> Result<(), E>>(
    r: &DataRange,
    hasher: &mut FxHasher,
    poller: &mut Poller<'_, E, F>,
) -> Result<(), E> {
    poller.tick()?;
    match r {
        DataRange::Datatype(d) => {
            0u8.hash(hasher);
            d.hash(hasher);
        }
        DataRange::IntersectionOf(rs) => {
            1u8.hash(hasher);
            rs.len().hash(hasher);
            for elem in rs {
                hash_dr_into_polled(elem, hasher, poller)?;
            }
        }
        DataRange::UnionOf(rs) => {
            2u8.hash(hasher);
            rs.len().hash(hasher);
            for elem in rs {
                hash_dr_into_polled(elem, hasher, poller)?;
            }
        }
        DataRange::ComplementOf(inner) => {
            3u8.hash(hasher);
            hash_dr_into_polled(inner, hasher, poller)?;
        }
        DataRange::OneOf(ls) => {
            4u8.hash(hasher);
            ls.len().hash(hasher);
            for l in ls {
                poller.tick()?;
                l.hash(hasher);
            }
        }
        DataRange::DatatypeRestriction(d, fs) => {
            5u8.hash(hasher);
            d.hash(hasher);
            fs.len().hash(hasher);
            for f in fs {
                poller.tick()?;
                f.hash(hasher);
            }
        }
    }
    Ok(())
}

/// Allocation-free, cooperatively polled structural hash of a `ClassExpression`,
/// consistent with `eq_ce_polled` (and `PartialEq`).
fn hash_ce_into_polled<E, F: FnMut() -> Result<(), E>>(
    c: &ClassExpression,
    hasher: &mut FxHasher,
    poller: &mut Poller<'_, E, F>,
) -> Result<(), E> {
    use ClassExpression as C;
    poller.tick()?;
    match c {
        C::Class(cl) => {
            0u8.hash(hasher);
            cl.hash(hasher);
        }
        C::ObjectIntersectionOf(cs) => {
            1u8.hash(hasher);
            cs.len().hash(hasher);
            for elem in cs {
                hash_ce_into_polled(elem, hasher, poller)?;
            }
        }
        C::ObjectUnionOf(cs) => {
            2u8.hash(hasher);
            cs.len().hash(hasher);
            for elem in cs {
                hash_ce_into_polled(elem, hasher, poller)?;
            }
        }
        C::ObjectComplementOf(f) => {
            3u8.hash(hasher);
            hash_ce_into_polled(f, hasher, poller)?;
        }
        C::ObjectOneOf(is) => {
            4u8.hash(hasher);
            is.len().hash(hasher);
            for i in is {
                poller.tick()?;
                i.hash(hasher);
            }
        }
        C::ObjectSomeValuesFrom(p, f) => {
            5u8.hash(hasher);
            p.hash(hasher);
            hash_ce_into_polled(f, hasher, poller)?;
        }
        C::ObjectAllValuesFrom(p, f) => {
            6u8.hash(hasher);
            p.hash(hasher);
            hash_ce_into_polled(f, hasher, poller)?;
        }
        C::ObjectHasValue(p, i) => {
            7u8.hash(hasher);
            p.hash(hasher);
            i.hash(hasher);
        }
        C::ObjectHasSelf(p) => {
            8u8.hash(hasher);
            p.hash(hasher);
        }
        C::ObjectMinCardinality(n, p, f) => {
            9u8.hash(hasher);
            n.hash(hasher);
            p.hash(hasher);
            match f {
                None => 0u8.hash(hasher),
                Some(inner) => {
                    1u8.hash(hasher);
                    hash_ce_into_polled(inner, hasher, poller)?;
                }
            }
        }
        C::ObjectMaxCardinality(n, p, f) => {
            10u8.hash(hasher);
            n.hash(hasher);
            p.hash(hasher);
            match f {
                None => 0u8.hash(hasher),
                Some(inner) => {
                    1u8.hash(hasher);
                    hash_ce_into_polled(inner, hasher, poller)?;
                }
            }
        }
        C::ObjectExactCardinality(n, p, f) => {
            11u8.hash(hasher);
            n.hash(hasher);
            p.hash(hasher);
            match f {
                None => 0u8.hash(hasher),
                Some(inner) => {
                    1u8.hash(hasher);
                    hash_ce_into_polled(inner, hasher, poller)?;
                }
            }
        }
        C::DataSomeValuesFrom(ps, r) => {
            12u8.hash(hasher);
            ps.len().hash(hasher);
            for p in ps {
                poller.tick()?;
                p.hash(hasher);
            }
            hash_dr_into_polled(r, hasher, poller)?;
        }
        C::DataAllValuesFrom(ps, r) => {
            13u8.hash(hasher);
            ps.len().hash(hasher);
            for p in ps {
                poller.tick()?;
                p.hash(hasher);
            }
            hash_dr_into_polled(r, hasher, poller)?;
        }
        C::DataHasValue(p, l) => {
            14u8.hash(hasher);
            p.hash(hasher);
            l.hash(hasher);
        }
        C::DataMinCardinality(n, p, r) => {
            15u8.hash(hasher);
            n.hash(hasher);
            p.hash(hasher);
            match r {
                None => 0u8.hash(hasher),
                Some(inner) => {
                    1u8.hash(hasher);
                    hash_dr_into_polled(inner, hasher, poller)?;
                }
            }
        }
        C::DataMaxCardinality(n, p, r) => {
            16u8.hash(hasher);
            n.hash(hasher);
            p.hash(hasher);
            match r {
                None => 0u8.hash(hasher),
                Some(inner) => {
                    1u8.hash(hasher);
                    hash_dr_into_polled(inner, hasher, poller)?;
                }
            }
        }
        C::DataExactCardinality(n, p, r) => {
            17u8.hash(hasher);
            n.hash(hasher);
            p.hash(hasher);
            match r {
                None => 0u8.hash(hasher),
                Some(inner) => {
                    1u8.hash(hasher);
                    hash_dr_into_polled(inner, hasher, poller)?;
                }
            }
        }
    }
    Ok(())
}

fn hash_ce_polled<E, F: FnMut() -> Result<(), E>>(
    c: &ClassExpression,
    poller: &mut Poller<'_, E, F>,
) -> Result<u64, E> {
    let mut hasher = FxHasher::default();
    hash_ce_into_polled(c, &mut hasher, poller)?;
    Ok(hasher.finish())
}

/// Allocation-free, cooperatively polled structural equality of `DataRange`.
fn eq_dr_polled<E, F: FnMut() -> Result<(), E>, const REDUCTION: bool>(
    a: &DataRange,
    b: &DataRange,
    poller: &mut Poller<'_, E, F, REDUCTION>,
) -> Result<bool, E> {
    poller.tick()?;
    match (a, b) {
        (DataRange::Datatype(x), DataRange::Datatype(y)) => Ok(x == y),
        (DataRange::IntersectionOf(xs), DataRange::IntersectionOf(ys))
        | (DataRange::UnionOf(xs), DataRange::UnionOf(ys)) => {
            if xs.len() != ys.len() {
                return Ok(false);
            }
            for (x, y) in xs.iter().zip(ys.iter()) {
                if !eq_dr_polled(x, y, poller)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (DataRange::ComplementOf(x), DataRange::ComplementOf(y)) => eq_dr_polled(x, y, poller),
        (DataRange::OneOf(xs), DataRange::OneOf(ys)) => {
            if xs.len() != ys.len() {
                return Ok(false);
            }
            for (x, y) in xs.iter().zip(ys.iter()) {
                poller.tick()?;
                if x != y {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (DataRange::DatatypeRestriction(dx, fx), DataRange::DatatypeRestriction(dy, fy)) => {
            if dx != dy || fx.len() != fy.len() {
                return Ok(false);
            }
            for (x, y) in fx.iter().zip(fy.iter()) {
                poller.tick()?;
                if x != y {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Allocation-free, cooperatively polled structural equality of `ClassExpression`.
fn eq_ce_polled<E, F: FnMut() -> Result<(), E>, const REDUCTION: bool>(
    a: &ClassExpression,
    b: &ClassExpression,
    poller: &mut Poller<'_, E, F, REDUCTION>,
) -> Result<bool, E> {
    use ClassExpression as C;
    poller.tick()?;
    match (a, b) {
        (C::Class(x), C::Class(y)) => Ok(x == y),
        (C::ObjectIntersectionOf(xs), C::ObjectIntersectionOf(ys))
        | (C::ObjectUnionOf(xs), C::ObjectUnionOf(ys)) => {
            if xs.len() != ys.len() {
                return Ok(false);
            }
            for (x, y) in xs.iter().zip(ys.iter()) {
                if !eq_ce_polled(x, y, poller)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (C::ObjectComplementOf(x), C::ObjectComplementOf(y)) => eq_ce_polled(x, y, poller),
        (C::ObjectOneOf(xs), C::ObjectOneOf(ys)) => {
            if xs.len() != ys.len() {
                return Ok(false);
            }
            #[cfg(test)]
            let mut probed = false;
            let mut all_eq = true;
            for (compared, (x, y)) in xs.iter().zip(ys.iter()).enumerate() {
                #[cfg(test)]
                if REDUCTION && compared == 16 {
                    super::admission_test::merge_phase_disjoint_dedup();
                    probed = true;
                }
                #[cfg(not(test))]
                let _ = compared;
                poller.tick()?;
                if x != y {
                    all_eq = false;
                    break;
                }
            }
            #[cfg(test)]
            if probed {
                super::admission_test::merge_phase_disjoint_dedup_done();
            }
            Ok(all_eq)
        }
        (C::ObjectSomeValuesFrom(px, fx), C::ObjectSomeValuesFrom(py, fy))
        | (C::ObjectAllValuesFrom(px, fx), C::ObjectAllValuesFrom(py, fy)) => {
            if px != py {
                return Ok(false);
            }
            eq_ce_polled(fx, fy, poller)
        }
        (C::ObjectHasValue(px, ix), C::ObjectHasValue(py, iy)) => Ok(px == py && ix == iy),
        (C::ObjectHasSelf(px), C::ObjectHasSelf(py)) => Ok(px == py),
        (C::ObjectMinCardinality(nx, px, fx), C::ObjectMinCardinality(ny, py, fy))
        | (C::ObjectMaxCardinality(nx, px, fx), C::ObjectMaxCardinality(ny, py, fy))
        | (C::ObjectExactCardinality(nx, px, fx), C::ObjectExactCardinality(ny, py, fy)) => {
            if nx != ny || px != py {
                return Ok(false);
            }
            match (fx, fy) {
                (None, None) => Ok(true),
                (Some(x), Some(y)) => eq_ce_polled(x, y, poller),
                _ => Ok(false),
            }
        }
        (C::DataSomeValuesFrom(px, rx), C::DataSomeValuesFrom(py, ry))
        | (C::DataAllValuesFrom(px, rx), C::DataAllValuesFrom(py, ry)) => {
            if px.len() != py.len() {
                return Ok(false);
            }
            for (x, y) in px.iter().zip(py.iter()) {
                poller.tick()?;
                if x != y {
                    return Ok(false);
                }
            }
            eq_dr_polled(rx, ry, poller)
        }
        (C::DataHasValue(px, lx), C::DataHasValue(py, ly)) => Ok(px == py && lx == ly),
        (C::DataMinCardinality(nx, px, rx), C::DataMinCardinality(ny, py, ry))
        | (C::DataMaxCardinality(nx, px, rx), C::DataMaxCardinality(ny, py, ry))
        | (C::DataExactCardinality(nx, px, rx), C::DataExactCardinality(ny, py, ry)) => {
            if nx != ny || px != py {
                return Ok(false);
            }
            match (rx, ry) {
                (None, None) => Ok(true),
                (Some(x), Some(y)) => eq_dr_polled(x, y, poller),
                _ => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

/// Structural equality for the Horn checker, which keeps its own polling cadence.
pub(super) fn class_eq_polled<E>(
    a: &ClassExpression,
    b: &ClassExpression,
    tick: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let mut poller = Poller::<_, _, false> {
        steps: 0,
        poll: tick,
    };
    eq_ce_polled(a, b, &mut poller)
}

/// Compares two sequences in the order that the derived `Ord` gives them, polling once per
/// element.
fn cmp_seq_polled<'x, 'p, T: 'x, E, F: FnMut() -> Result<(), E>>(
    xs: impl IntoIterator<Item = &'x T>,
    ys: impl IntoIterator<Item = &'x T>,
    poller: &mut Poller<'p, E, F>,
    mut cmp: impl FnMut(&'x T, &'x T, &mut Poller<'p, E, F>) -> Result<std::cmp::Ordering, E>,
) -> Result<std::cmp::Ordering, E> {
    use std::cmp::Ordering;
    let (mut xs, mut ys) = (xs.into_iter(), ys.into_iter());
    loop {
        poller.tick()?;
        match (xs.next(), ys.next()) {
            (None, None) => return Ok(Ordering::Equal),
            (None, Some(_)) => return Ok(Ordering::Less),
            (Some(_), None) => return Ok(Ordering::Greater),
            (Some(x), Some(y)) => {
                let order = cmp(x, y, poller)?;
                if order.is_ne() {
                    return Ok(order);
                }
            }
        }
    }
}

/// Compares two leaves of the same kind, which hold no nested expression or set.
fn cmp_leaf_polled<'p, T: Ord, E, F: FnMut() -> Result<(), E>>(
    x: &T,
    y: &T,
    _: &mut Poller<'p, E, F>,
) -> Result<std::cmp::Ordering, E> {
    Ok(x.cmp(y))
}

/// Compares two optional expressions, with `None` first as the derived `Ord` has it.
fn cmp_opt_polled<'x, 'p, T, E, F: FnMut() -> Result<(), E>>(
    x: Option<&'x T>,
    y: Option<&'x T>,
    poller: &mut Poller<'p, E, F>,
    cmp: impl FnOnce(&'x T, &'x T, &mut Poller<'p, E, F>) -> Result<std::cmp::Ordering, E>,
) -> Result<std::cmp::Ordering, E> {
    use std::cmp::Ordering;
    match (x, y) {
        (None, None) => Ok(Ordering::Equal),
        (None, Some(_)) => Ok(Ordering::Less),
        (Some(_), None) => Ok(Ordering::Greater),
        (Some(x), Some(y)) => cmp(x, y, poller),
    }
}

/// Cooperatively polled structural order of `DataRange`, equal to its derived `Ord`.
fn cmp_dr_polled<'p, E, F: FnMut() -> Result<(), E>>(
    a: &DataRange,
    b: &DataRange,
    poller: &mut Poller<'p, E, F>,
) -> Result<std::cmp::Ordering, E> {
    use DataRange as D;
    poller.tick()?;
    match (a, b) {
        (D::Datatype(x), D::Datatype(y)) => Ok(x.cmp(y)),
        (D::IntersectionOf(xs), D::IntersectionOf(ys)) | (D::UnionOf(xs), D::UnionOf(ys)) => {
            cmp_seq_polled(xs, ys, poller, cmp_dr_polled)
        }
        (D::ComplementOf(x), D::ComplementOf(y)) => cmp_dr_polled(x, y, poller),
        (D::OneOf(xs), D::OneOf(ys)) => cmp_seq_polled(xs, ys, poller, cmp_leaf_polled),
        (D::DatatypeRestriction(dx, fx), D::DatatypeRestriction(dy, fy)) => match dx.cmp(dy) {
            std::cmp::Ordering::Equal => cmp_seq_polled(fx, fy, poller, cmp_leaf_polled),
            order => Ok(order),
        },
        _ => {
            // different kinds compare by their discriminants alone
            debug_assert_ne!(std::mem::discriminant(a), std::mem::discriminant(b));
            Ok(a.cmp(b))
        }
    }
}

/// Cooperatively polled structural order of `ClassExpression`, equal to its derived `Ord`.
fn cmp_ce_polled<'p, E, F: FnMut() -> Result<(), E>>(
    a: &ClassExpression,
    b: &ClassExpression,
    poller: &mut Poller<'p, E, F>,
) -> Result<std::cmp::Ordering, E> {
    use ClassExpression as C;
    use std::cmp::Ordering;
    poller.tick()?;
    match (a, b) {
        (C::Class(x), C::Class(y)) => Ok(x.cmp(y)),
        (C::ObjectIntersectionOf(xs), C::ObjectIntersectionOf(ys))
        | (C::ObjectUnionOf(xs), C::ObjectUnionOf(ys)) => {
            cmp_seq_polled(xs, ys, poller, cmp_ce_polled)
        }
        (C::ObjectComplementOf(x), C::ObjectComplementOf(y)) => cmp_ce_polled(x, y, poller),
        (C::ObjectOneOf(xs), C::ObjectOneOf(ys)) => cmp_seq_polled(xs, ys, poller, cmp_leaf_polled),
        (C::ObjectSomeValuesFrom(px, fx), C::ObjectSomeValuesFrom(py, fy))
        | (C::ObjectAllValuesFrom(px, fx), C::ObjectAllValuesFrom(py, fy)) => match px.cmp(py) {
            Ordering::Equal => cmp_ce_polled(fx, fy, poller),
            order => Ok(order),
        },
        (C::ObjectHasValue(px, ix), C::ObjectHasValue(py, iy)) => Ok((px, ix).cmp(&(py, iy))),
        (C::ObjectHasSelf(px), C::ObjectHasSelf(py)) => Ok(px.cmp(py)),
        (C::ObjectMinCardinality(nx, px, fx), C::ObjectMinCardinality(ny, py, fy))
        | (C::ObjectMaxCardinality(nx, px, fx), C::ObjectMaxCardinality(ny, py, fy))
        | (C::ObjectExactCardinality(nx, px, fx), C::ObjectExactCardinality(ny, py, fy)) => {
            match (nx, px).cmp(&(ny, py)) {
                Ordering::Equal => {
                    cmp_opt_polled(fx.as_deref(), fy.as_deref(), poller, cmp_ce_polled)
                }
                order => Ok(order),
            }
        }
        (C::DataSomeValuesFrom(px, rx), C::DataSomeValuesFrom(py, ry))
        | (C::DataAllValuesFrom(px, rx), C::DataAllValuesFrom(py, ry)) => {
            match cmp_seq_polled(px, py, poller, cmp_leaf_polled)? {
                Ordering::Equal => cmp_dr_polled(rx, ry, poller),
                order => Ok(order),
            }
        }
        (C::DataHasValue(px, lx), C::DataHasValue(py, ly)) => Ok((px, lx).cmp(&(py, ly))),
        (C::DataMinCardinality(nx, px, rx), C::DataMinCardinality(ny, py, ry))
        | (C::DataMaxCardinality(nx, px, rx), C::DataMaxCardinality(ny, py, ry))
        | (C::DataExactCardinality(nx, px, rx), C::DataExactCardinality(ny, py, ry)) => {
            match (nx, px).cmp(&(ny, py)) {
                Ordering::Equal => cmp_opt_polled(rx.as_ref(), ry.as_ref(), poller, cmp_dr_polled),
                order => Ok(order),
            }
        }
        _ => {
            // different kinds compare by their discriminants alone
            debug_assert_ne!(std::mem::discriminant(a), std::mem::discriminant(b));
            Ok(a.cmp(b))
        }
    }
}

/// Cooperatively polled structural order of the key and bound axioms, equal to the derived
/// `Ord`. The key and bound tie-breaks pass only these kinds.
fn cmp_axiom_polled<'p, E, F: FnMut() -> Result<(), E>>(
    a: &AxiomKind,
    b: &AxiomKind,
    poller: &mut Poller<'p, E, F>,
) -> Result<std::cmp::Ordering, E> {
    use AxiomKind as K;
    use std::cmp::Ordering;
    poller.tick()?;
    match (a, b) {
        (K::SubClassOf(sx, cx), K::SubClassOf(sy, cy)) => match cmp_ce_polled(sx, sy, poller)? {
            Ordering::Equal => cmp_ce_polled(cx, cy, poller),
            order => Ok(order),
        },
        (K::EquivalentClasses(xs), K::EquivalentClasses(ys)) => {
            cmp_seq_polled(xs, ys, poller, cmp_ce_polled)
        }
        (K::HasKey(cx, ox, dx), K::HasKey(cy, oy, dy)) => {
            let mut order = cmp_ce_polled(cx, cy, poller)?;
            if order.is_eq() {
                order = cmp_seq_polled(ox, oy, poller, cmp_leaf_polled)?;
            }
            if order.is_eq() {
                order = cmp_seq_polled(dx, dy, poller, cmp_leaf_polled)?;
            }
            Ok(order)
        }
        _ => {
            // different kinds compare by their discriminants alone
            debug_assert_ne!(std::mem::discriminant(a), std::mem::discriminant(b));
            Ok(a.cmp(b))
        }
    }
}

struct DisjointImage {
    expr: ClassExpression,
    bytes: usize,
    dup: Option<(ClassExpression, usize)>,
    next_same_hash: Option<usize>,
}

#[allow(clippy::too_many_arguments)]
fn disjoint_budgeted<E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    cx: &mut Cx,
    cs: &Multiset<ClassExpression>,
    union_class: Option<&Class>,
    origin_i: usize,
    out: &mut Reduction,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    let mut images: Vec<DisjointImage> = Vec::new();
    let mut by_hash: BTreeMap<u64, usize> = BTreeMap::new();
    let mut images_vec_bytes = 0usize;
    let mut images_elem_bytes = 0usize;
    let mut by_hash_tree_bytes = 0usize;

    #[cfg(test)]
    let mut probed = false;
    for (idx, elem) in cs.iter().enumerate() {
        #[cfg(test)]
        if idx == 1 {
            super::admission_test::merge_phase_retarget();
            probed = true;
        }
        #[cfg(not(test))]
        let _ = idx;
        poller.tick()?;
        let Ok(d_bytes) = estimate_ce_polled(elem, poller)? else {
            unreachable!("retarget_eligible_polled already validated disjoint operands");
        };
        if !budget.try_temp(d_bytes) {
            return Ok(false);
        }
        let Ok(d) = cx.ce_polled(elem, poller)? else {
            unreachable!("retarget_eligible_polled already validated disjoint operands");
        };
        let h = hash_ce_polled(&d, poller)?;
        let head = by_hash.get(&h).copied();
        let mut cur = head;
        let mut found = None;
        while let Some(i) = cur {
            poller.tick()?;
            if eq_ce_polled(&images[i].expr, &d, poller)? {
                found = Some(i);
                break;
            }
            cur = images[i].next_same_hash;
        }
        if let Some(i) = found {
            if images[i].dup.is_none() {
                images[i].dup = Some((d, d_bytes));
                budget.held = budget.held.saturating_add(d_bytes);
            }
        } else {
            let img_vec_grow = if images.len() == images.capacity() {
                let Some(new_cap) = super::dl_clause::next_vec_cap(
                    images.capacity(),
                    std::mem::size_of::<DisjointImage>(),
                ) else {
                    return Ok(false);
                };
                let Some(bytes) = new_cap.checked_mul(std::mem::size_of::<DisjointImage>()) else {
                    return Ok(false);
                };
                bytes
            } else {
                0
            };
            let (hash_next, hash_delta) = if head.is_none() {
                let next = btree_map_bytes::<u64, usize>(by_hash.len() + 1);
                (next, next.saturating_sub(by_hash_tree_bytes))
            } else {
                (by_hash_tree_bytes, 0)
            };
            if img_vec_grow > 0 || hash_delta > 0 {
                let Some(need) = d_bytes
                    .checked_add(img_vec_grow)
                    .and_then(|b| b.checked_add(hash_delta))
                else {
                    return Ok(false);
                };
                if !budget.try_temp(need) {
                    return Ok(false);
                }
            }
            let new_idx = images.len();
            let old_cap = images.capacity();
            let prev = by_hash.insert(h, new_idx);
            let actual_hash_delta = if prev.is_none() {
                by_hash_tree_bytes = hash_next;
                hash_delta
            } else {
                0
            };
            images.push(DisjointImage {
                expr: d,
                bytes: d_bytes,
                dup: None,
                next_same_hash: prev,
            });
            let vec_delta = images
                .capacity()
                .saturating_sub(old_cap)
                .saturating_mul(std::mem::size_of::<DisjointImage>());
            images_vec_bytes = images_vec_bytes.saturating_add(vec_delta);
            images_elem_bytes = images_elem_bytes.saturating_add(d_bytes);
            budget.held = budget
                .held
                .saturating_add(d_bytes)
                .saturating_add(vec_delta)
                .saturating_add(actual_hash_delta);
        }
    }
    #[cfg(test)]
    if probed {
        super::admission_test::merge_phase_retarget_done();
    }
    drop(by_hash);
    budget.release(by_hash_tree_bytes);

    let mut i = 0;
    while i < images.len() {
        poller.tick()?;
        if let Some((d, d_h)) = images[i].dup.take() {
            let removed = images.swap_remove(i);
            images_elem_bytes -= removed.bytes;
            budget.release(removed.bytes);
            drop(removed);
            let ax_heap = d_h.saturating_add(vocab::OWL_NOTHING.len());
            if !push_axiom_polled(out, budget, origin_i, ax_heap, d_h, || {
                Ok(AxiomKind::SubClassOf(
                    d,
                    ClassExpression::Class(Class::nothing()),
                ))
            })? {
                return Ok(false);
            }
        } else {
            i += 1;
        }
    }

    if images.len() >= 2 {
        let set_tree_bytes = btree_set_bytes::<ClassExpression>(images.len());
        if !budget.try_add(set_tree_bytes) {
            return Ok(false);
        }
        let members_bytes = images
            .len()
            .saturating_mul(std::mem::size_of::<ClassExpression>());
        if !budget.try_add(members_bytes) {
            return Ok(false);
        }
        let mut set = BTreeSet::new();
        for entry in images.drain(..) {
            poller.tick()?;
            set.insert(entry.expr);
        }
        drop(images);
        budget.release(images_vec_bytes);
        let members = Multiset::from(set);
        budget.release(set_tree_bytes);
        let preheld = members_bytes.saturating_add(images_elem_bytes);
        match union_class {
            None => {
                if !push_axiom_polled(out, budget, origin_i, preheld, preheld, || {
                    Ok(AxiomKind::DisjointClasses(members))
                })? {
                    return Ok(false);
                }
            }
            Some(c) => {
                let ax_heap = preheld.saturating_add(c.as_str().len());
                if !push_axiom_polled(out, budget, origin_i, ax_heap, preheld, || {
                    Ok(AxiomKind::DisjointUnion(c.clone(), members))
                })? {
                    return Ok(false);
                }
            }
        }
    } else {
        match union_class {
            None => {
                drop(images);
                budget.release(images_vec_bytes.saturating_add(images_elem_bytes));
            }
            Some(c) => {
                let single = images.pop();
                drop(images);
                budget.release(images_vec_bytes);
                if let Some(entry) = single {
                    let d = entry.expr;
                    let d_h = entry.bytes;
                    if !matches!(&d, ClassExpression::Class(dc) if dc == c) {
                        let ax_heap = btree_set_bytes::<ClassExpression>(2)
                            .saturating_add(c.as_str().len())
                            .saturating_add(d_h);
                        if !push_axiom_polled(out, budget, origin_i, ax_heap, d_h, || {
                            Ok(AxiomKind::EquivalentClasses(btree_set_2(
                                ClassExpression::Class(c.clone()),
                                d,
                            )))
                        })? {
                            return Ok(false);
                        }
                    } else {
                        drop(d);
                        budget.release(d_h);
                    }
                } else if c.as_str() != vocab::OWL_NOTHING {
                    let ax_heap = c.as_str().len().saturating_add(vocab::OWL_NOTHING.len());
                    if !push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                        Ok(AxiomKind::SubClassOf(
                            ClassExpression::Class(c.clone()),
                            ClassExpression::Class(Class::nothing()),
                        ))
                    })? {
                        return Ok(false);
                    }
                }
            }
        }
    }
    Ok(true)
}

/// Streams retargeted axioms for a pre-validated `k` directly into `out`, pre-admitting
/// every rewritten payload and overlapping buffer before construction and polling
/// cooperatively per operand/emitted axiom. Returns `Ok(false)` when `budget` declines.
#[allow(clippy::too_many_arguments)]
fn retarget_into<E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    cx: &mut Cx,
    k: &AxiomKind,
    min_domain: usize,
    origin_i: usize,
    out: &mut Reduction,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    use AxiomKind as K;
    use ClassExpression as C;
    let u_len = PREFIX.len() + 1;
    match k {
        K::SubClassOf(C::ObjectSomeValuesFrom(role, filler), sup)
            if is_top(role) && too_small_for_domain(sup, min_domain) =>
        {
            let (expression, constant, complement) = match filler.as_ref() {
                C::ObjectComplementOf(inner) => (inner.as_ref(), vocab::OWL_THING, true),
                expression => (expression, vocab::OWL_NOTHING, false),
            };
            let Ok(heap) = estimate_ce_polled(expression, poller)? else {
                unreachable!("pre-validated");
            };
            let heap = heap.saturating_add(constant.len());
            push_axiom_polled(out, budget, origin_i, heap, 0, || {
                let expression = cx.ce_polled(expression, poller)?.expect("pre-validated");
                let constant = C::Class(Class::new(constant));
                Ok(if complement {
                    K::SubClassOf(constant, expression)
                } else {
                    K::SubClassOf(expression, constant)
                })
            })
        }
        K::SubClassOf(a, b) => {
            let Ok(ah) = estimate_ce_polled(a, poller)? else {
                unreachable!("pre-validated");
            };
            let Ok(bh) = estimate_ce_polled(b, poller)? else {
                unreachable!("pre-validated");
            };
            let ax_heap = ah.saturating_add(bh);
            push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                let ra = cx.ce_polled(a, poller)?.expect("pre-validated");
                let rb = cx.ce_polled(b, poller)?.expect("pre-validated");
                Ok(K::SubClassOf(ra, rb))
            })
        }
        K::EquivalentClasses(cs) => {
            let mut ax_heap = btree_set_bytes::<ClassExpression>(cs.len());
            #[cfg(test)]
            let mut probed = false;
            for (idx, c) in cs.iter().enumerate() {
                #[cfg(test)]
                if idx == 1 {
                    super::admission_test::merge_phase_retarget();
                    probed = true;
                }
                #[cfg(not(test))]
                let _ = idx;
                let Ok(h) = estimate_ce_polled(c, poller)? else {
                    unreachable!("pre-validated");
                };
                ax_heap = ax_heap.saturating_add(h);
            }
            #[cfg(test)]
            if probed {
                super::admission_test::merge_phase_retarget_done();
            }
            push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                let rcs = cx.ces_polled(cs, poller)?.expect("pre-validated");
                Ok(K::EquivalentClasses(rcs))
            })
        }
        K::DisjointClasses(cs) => disjoint_budgeted(cx, cs, None, origin_i, out, budget, poller),
        K::DisjointUnion(c, cs) => {
            disjoint_budgeted(cx, cs, Some(c), origin_i, out, budget, poller)
        }
        K::ClassAssertion(c, i) => {
            let Ok(ch) = estimate_ce_polled(c, poller)? else {
                unreachable!("pre-validated");
            };
            let ax_heap = ch.saturating_add(ind_retained_bytes(i));
            push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                let rc = cx.ce_polled(c, poller)?.expect("pre-validated");
                Ok(K::ClassAssertion(rc, i.clone()))
            })
        }
        // every element is in the domain and in the range of the universal property
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) if is_top(p) => {
            let Ok(ch) = estimate_ce_polled(c, poller)? else {
                unreachable!("pre-validated");
            };
            let ax_heap = vocab::OWL_THING.len().saturating_add(ch);
            push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                let rc = cx.ce_polled(c, poller)?.expect("pre-validated");
                Ok(K::SubClassOf(ClassExpression::Class(Class::thing()), rc))
            })
        }
        K::ObjectPropertyDomain(p, c) => {
            let Ok(ch) = estimate_ce_polled(c, poller)? else {
                unreachable!("pre-validated");
            };
            let ax_heap = p.named().as_str().len().saturating_add(ch);
            push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                let rc = cx.ce_polled(c, poller)?.expect("pre-validated");
                Ok(K::ObjectPropertyDomain(p.clone(), rc))
            })
        }
        K::ObjectPropertyRange(p, c) => {
            let Ok(ch) = estimate_ce_polled(c, poller)? else {
                unreachable!("pre-validated");
            };
            let ax_heap = p.named().as_str().len().saturating_add(ch);
            push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                let rc = cx.ce_polled(c, poller)?.expect("pre-validated");
                Ok(K::ObjectPropertyRange(p.clone(), rc))
            })
        }
        K::SubObjectPropertyOf(_, sup) if is_top(sup) => Ok(true),
        K::SubObjectPropertyOf(s, sup) => {
            let sub_heap = match s {
                SubObjectPropertyExpression::Expression(p) => ope_rewritten_bytes(p),
                SubObjectPropertyExpression::Chain(ps) => {
                    let mut sum = ps
                        .len()
                        .saturating_mul(std::mem::size_of::<ObjectPropertyExpression>());
                    for p in ps {
                        poller.tick()?;
                        sum = sum.saturating_add(ope_rewritten_bytes(p));
                    }
                    sum
                }
            };
            let ax_heap = sup.named().as_str().len().saturating_add(sub_heap);
            push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                let rs = match s {
                    SubObjectPropertyExpression::Expression(p) => {
                        SubObjectPropertyExpression::Expression(cx.ope(p))
                    }
                    SubObjectPropertyExpression::Chain(ps) => {
                        let mut chain = Vec::with_capacity(ps.len());
                        #[cfg(test)]
                        let mut probed = false;
                        for (idx, p) in ps.iter().enumerate() {
                            #[cfg(test)]
                            if idx == 1 {
                                super::admission_test::merge_phase_retarget();
                                probed = true;
                            }
                            #[cfg(not(test))]
                            let _ = idx;
                            poller.tick()?;
                            chain.push(cx.ope(p));
                        }
                        #[cfg(test)]
                        if probed {
                            super::admission_test::merge_phase_retarget_done();
                        }
                        SubObjectPropertyExpression::Chain(chain)
                    }
                };
                Ok(K::SubObjectPropertyOf(rs, sup.clone()))
            })
        }
        // the properties equivalent to the universal property are below it
        K::EquivalentObjectProperties(ps) => {
            #[cfg(test)]
            let mut emitted = 0usize;
            #[cfg(test)]
            let mut probed = false;
            for p in ps {
                poller.tick()?;
                if is_top(p) {
                    continue;
                }
                #[cfg(test)]
                if emitted == 1 {
                    super::admission_test::merge_phase_retarget();
                    probed = true;
                }
                let ax_heap = u_len.saturating_add(p.named().as_str().len());
                if !push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                    cx.used = true;
                    Ok(K::SubObjectPropertyOf(
                        SubObjectPropertyExpression::Expression(
                            ObjectPropertyExpression::Property(u()),
                        ),
                        p.clone(),
                    ))
                })? {
                    return Ok(false);
                }
                #[cfg(test)]
                {
                    emitted += 1;
                }
            }
            #[cfg(test)]
            if probed {
                super::admission_test::merge_phase_retarget_done();
            }
            Ok(true)
        }
        K::InverseObjectProperties(p, q) => match (is_top(p), is_top(q)) {
            (true, true) => Ok(true),
            (true, false) | (false, true) => {
                let other = if is_top(p) { q } else { p };
                let ax_heap = u_len.saturating_add(other.named().as_str().len());
                push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                    cx.used = true;
                    Ok(K::SubObjectPropertyOf(
                        SubObjectPropertyExpression::Expression(
                            ObjectPropertyExpression::Property(u()),
                        ),
                        other.clone(),
                    ))
                })
            }
            _ => unreachable!("pre-validated"),
        },
        K::SymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p)
        | K::ReflexiveObjectProperty(p)
            if is_top(p) =>
        {
            Ok(true)
        }
        K::ObjectPropertyAssertion(p, ..) if is_top(p) => Ok(true),
        K::NegativeObjectPropertyAssertion(p, a, b) => {
            let ax_heap = ope_rewritten_bytes(p)
                .saturating_add(ind_retained_bytes(a))
                .saturating_add(ind_retained_bytes(b));
            push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                Ok(K::NegativeObjectPropertyAssertion(
                    cx.ope(p),
                    a.clone(),
                    b.clone(),
                ))
            })
        }
        _ => unreachable!("pre-validated"),
    }
}

/// Outcome of scanning one axiom during `plan_budgeted`.
enum Blocked {
    Ok,
    Ineligible,
    BudgetDeclined,
}

enum VisitStop<E> {
    Ineligible,
    BudgetDeclined,
    Poll(E),
}

/// Borrowed signature key for restoring classes and named individuals of replaced axioms
/// without cloning IRI strings before `push_axiom_polled` admits them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SigRef<'a> {
    Class(&'a Class),
    NamedIndividual(&'a NamedIndividual),
}

/// Whether the axioms hold something that keeps a rooted run of Tier D from them whatever
/// the rewriting does, unsupported data, the bottom property or a name with
/// the prefix of the made-up names, admitting each newly added canonical individual
/// reference into `inds` against `budget` without cloning IRIs and with per-entity
/// cooperative polling.
fn blocked<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    k: &'a AxiomKind,
    inds: &mut BTreeSet<&'a NamedIndividual>,
    min_domain: &mut usize,
    canon: Option<&'a super::index::CanonMap>,
    data: &mut Option<bool>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Blocked, E> {
    // Pass A: zero-allocation eligibility check + per-entity polling before admitting
    // any individual reference, so ineligible axioms always report `Ineligible`.
    #[cfg(test)]
    let mut visited = 0usize;
    #[cfg(test)]
    let mut probed = false;
    let check = visit_axiom_entities(k, &mut |e| {
        #[cfg(test)]
        {
            if visited == 16 {
                super::admission_test::merge_phase_blocked_scan();
                probed = true;
            }
            visited += 1;
        }
        poller.tick().map_err(VisitStop::Poll)?;
        if e.iri_str().is_some_and(|s| s.starts_with(PREFIX)) {
            return Err(VisitStop::Ineligible);
        }
        match e {
            EntityRef::DataProperty(d)
                if matches!(
                    d.as_str(),
                    vocab::OWL_TOP_DATA_PROPERTY | vocab::OWL_BOTTOM_DATA_PROPERTY
                ) =>
            {
                Err(VisitStop::Ineligible)
            }
            EntityRef::DataProperty(_) | EntityRef::Datatype(_) => match data {
                Some(used) => {
                    *used = true;
                    Ok(())
                }
                None => Err(VisitStop::Ineligible),
            },
            EntityRef::ObjectProperty(p) if p.as_str() == vocab::OWL_BOTTOM_OBJECT_PROPERTY => {
                Err(VisitStop::Ineligible)
            }
            _ => Ok(()),
        }
    });
    match check {
        Ok(()) => {}
        Err(VisitStop::Ineligible) => return Ok(Blocked::Ineligible),
        Err(VisitStop::Poll(e)) => return Err(e),
        Err(VisitStop::BudgetDeclined) => unreachable!(),
    }
    #[cfg(test)]
    if probed {
        super::admission_test::merge_phase_blocked_scan_done();
    }
    if let AxiomKind::DifferentIndividuals(individuals) = k
        && individuals.len() > *min_domain
    {
        let mut last = None;
        let mut distinct = 0;
        for individual in individuals {
            poller.tick()?;
            // DifferentIndividuals uses a sorted multiset. Count each member once.
            if last != Some(individual) {
                distinct += 1;
                last = Some(individual);
            }
        }
        *min_domain = (*min_domain).max(distinct);
    }
    // Pass B: collect borrowed canonical `&'a NamedIndividual` references with exact
    // `BTreeSet` node pre-admission and zero string cloning.
    let collect = visit_axiom_entities(k, &mut |e| {
        poller.tick().map_err(VisitStop::Poll)?;
        if let EntityRef::NamedIndividual(i) = e {
            let rep = canon.and_then(|m| m.get(i)).unwrap_or(i);
            if !inds.contains(&rep) {
                let old_tree = btree_set_bytes::<&NamedIndividual>(inds.len());
                let new_tree = btree_set_bytes::<&NamedIndividual>(inds.len() + 1);
                let add = new_tree.saturating_sub(old_tree);
                if !budget.try_add(add) {
                    return Err(VisitStop::BudgetDeclined);
                }
                inds.insert(rep);
            }
        }
        Ok(())
    });
    match collect {
        Ok(()) => Ok(Blocked::Ok),
        Err(VisitStop::BudgetDeclined) => Ok(Blocked::BudgetDeclined),
        Err(VisitStop::Poll(e)) => Err(e),
        Err(VisitStop::Ineligible) => unreachable!(),
    }
}

/// One enumeration of named individuals that bounds a key class.
#[derive(Clone, Copy)]
struct KeyBound<'a> {
    class: &'a ClassExpression,
    individuals: &'a BTreeSet<Individual>,
    origin: Option<usize>,
}

/// The hash indexes structurally equal key expressions. Every hit still compares the
/// expression, and equal-hash entries stay in original axiom order.
type KeyBounds<'a> = BTreeMap<(u64, usize), KeyBound<'a>>;

/// Finds one positive enumeration. Taking a conjunct is sound, whereas the spelled names
/// in two enumerations cannot be intersected because different names can denote one element.
fn named_nominal<'a, E, P: FnMut() -> Result<(), E>>(
    c: &'a ClassExpression,
    poller: &mut Poller<'_, E, P>,
) -> Result<Option<&'a BTreeSet<Individual>>, E> {
    poller.tick()?;
    match c {
        ClassExpression::ObjectOneOf(inds) if !inds.is_empty() => {
            for i in inds {
                poller.tick()?;
                if !matches!(i, Individual::Named(_)) {
                    return Ok(None);
                }
            }
            Ok(Some(inds))
        }
        ClassExpression::ObjectIntersectionOf(cs) => {
            for c in cs {
                if let Some(inds) = named_nominal(c, poller)? {
                    return Ok(Some(inds));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Indexes a subclass's whole left side or each of an equivalence's operands. The proof of
/// the bound uses only the positive nominal expression found on the other side.
fn index_key_bounds<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    k: &'a AxiomKind,
    origin: usize,
    bounds: &mut KeyBounds<'a>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    let mut save = |class, individuals, poller: &mut Poller<'_, E, P>| {
        let hash = hash_ce_polled(class, poller)?;
        let len = bounds.len();
        let old = btree_map_bytes::<(u64, usize), KeyBound<'_>>(len);
        let new = btree_map_bytes::<(u64, usize), KeyBound<'_>>(len + 1);
        if !budget.try_add(new.saturating_sub(old)) {
            return Ok(false);
        }
        bounds.insert(
            (hash, len),
            KeyBound {
                class,
                individuals,
                origin: Some(origin),
            },
        );
        Ok(true)
    };
    match k {
        AxiomKind::SubClassOf(sub, sup) => {
            if let Some(inds) = named_nominal(sup, poller)? {
                return save(sub, inds, poller);
            }
        }
        AxiomKind::EquivalentClasses(cs) => {
            for c in cs {
                if let Some(inds) = named_nominal(c, poller)? {
                    for class in cs {
                        if !save(class, inds, poller)? {
                            return Ok(false);
                        }
                    }
                    break;
                }
            }
        }
        _ => {}
    }
    Ok(true)
}

/// The bound that a key uses, with its canonical subjects and their admitted bytes.
struct SelectedBound<'a> {
    bound: KeyBound<'a>,
    subjects: Vec<&'a NamedIndividual>,
    bytes: usize,
}

/// Selects the bound of a key among its own enumeration and the indexed bounds of a
/// structurally equal class. The fewest canonical subjects win, then the smaller subject
/// list, then the key's own enumeration and then the smaller bounding axiom, so the choice
/// depends on the bounds and not on the order of the axioms. The counting pass and the
/// emission call it alike, so they count, emit and record the same bound. Returns
/// `Ok(Err(()))` when `budget` declines a count or a subject list.
///
/// With several candidates, a first pass counts each one's canonical subjects with one
/// candidate's tree at a time and keeps only the counts, and a second pass collects the
/// subject lists of the candidates with the fewest subjects. Every list held at once
/// therefore has the same length, so the temporary memory that the selection asks
/// `budget` to admit does not depend on the order of the candidates.
#[allow(clippy::type_complexity)]
fn select_key_bound<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    c: &'a ClassExpression,
    axioms: &[&'a AxiomKind],
    bounds: &KeyBounds<'a>,
    canon: Option<&'a super::index::CanonMap>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Result<Option<SelectedBound<'a>>, ()>, E> {
    let own = named_nominal(c, poller)?.map(|individuals| KeyBound {
        class: c,
        individuals,
        origin: None,
    });
    let hash = hash_ce_polled(c, poller)?;
    let mut candidates = 0usize;
    let mut only = None;
    visit_key_bounds(c, own, hash, bounds, poller, |bound, _| {
        candidates += 1;
        only = Some(bound);
        Ok(true)
    })?;
    let Some(only) = only else {
        return Ok(Ok(None));
    };
    if candidates == 1 {
        let Some((subjects, bytes)) = key_subjects(only.individuals, canon, budget, poller)? else {
            return Ok(Err(()));
        };
        return Ok(Ok(Some(SelectedBound {
            bound: only,
            subjects,
            bytes,
        })));
    }
    let Some(count_bytes) = candidates.checked_mul(std::mem::size_of::<usize>()) else {
        return Ok(Err(()));
    };
    if !budget.try_add(count_bytes) {
        return Ok(Err(()));
    }
    let mut counts = Vec::with_capacity(candidates);
    let counted = visit_key_bounds(c, own, hash, bounds, poller, |bound, poller| {
        let Some(count) = key_subject_count(bound.individuals, canon, budget, poller)? else {
            return Ok(false);
        };
        counts.push(count);
        Ok(true)
    })?;
    let mut best = None;
    let mut collected = counted;
    if counted {
        let mut fewest = usize::MAX;
        for &count in &counts {
            poller.tick()?;
            fewest = fewest.min(count);
        }
        let mut at = 0;
        collected = visit_key_bounds(c, own, hash, bounds, poller, |bound, poller| {
            at += 1;
            if counts[at - 1] != fewest {
                return Ok(true);
            }
            consider_key_bound(bound, axioms, canon, &mut best, budget, poller)
        })?;
    }
    drop(counts);
    budget.release(count_bytes);
    if !collected {
        if let Some(kept) = best.take() {
            drop(kept.subjects);
            budget.release(kept.bytes);
        }
        return Ok(Err(()));
    }
    Ok(Ok(best))
}

/// Calls `visit` with the key's own enumeration and then with each indexed bound of a
/// structurally equal class, in index order, and stops when `visit` returns `false`.
fn visit_key_bounds<'a, 'p, E, P: FnMut() -> Result<(), E>>(
    c: &'a ClassExpression,
    own: Option<KeyBound<'a>>,
    hash: u64,
    bounds: &KeyBounds<'a>,
    poller: &mut Poller<'p, E, P>,
    mut visit: impl FnMut(KeyBound<'a>, &mut Poller<'p, E, P>) -> Result<bool, E>,
) -> Result<bool, E> {
    if let Some(own) = own
        && !visit(own, poller)?
    {
        return Ok(false);
    }
    for bound in bounds
        .range((hash, 0)..=(hash, usize::MAX))
        .map(|(_, bound)| *bound)
    {
        if eq_ce_polled(c, bound.class, poller)? && !visit(bound, poller)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Keeps `bound` in `best` when it precedes the bound kept so far, and releases the subject
/// list that loses. Returns `Ok(false)` when `budget` declines the subject list.
fn consider_key_bound<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    bound: KeyBound<'a>,
    axioms: &[&'a AxiomKind],
    canon: Option<&'a super::index::CanonMap>,
    best: &mut Option<SelectedBound<'a>>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    let Some((subjects, bytes)) = key_subjects(bound.individuals, canon, budget, poller)? else {
        return Ok(false);
    };
    let better = match best {
        None => true,
        Some(kept) => {
            let mut order = subjects.len().cmp(&kept.subjects.len());
            if order.is_eq() {
                for (a, b) in subjects.iter().zip(&kept.subjects) {
                    poller.tick()?;
                    order = a.cmp(b);
                    if !order.is_eq() {
                        break;
                    }
                }
            }
            if order.is_eq() {
                // Equal subject lists give the same reduction, and the bounding axiom
                // decides only the provenance.
                order = match (bound.origin, kept.bound.origin) {
                    (None, None) => std::cmp::Ordering::Equal,
                    (None, Some(_)) => std::cmp::Ordering::Less,
                    (Some(_), None) => std::cmp::Ordering::Greater,
                    (Some(a), Some(b)) => cmp_axiom_polled(axioms[a], axioms[b], poller)?,
                };
            }
            order.is_lt()
        }
    };
    if better {
        if let Some(old) = best.take() {
            drop(old.subjects);
            budget.release(old.bytes);
        }
        *best = Some(SelectedBound {
            bound,
            subjects,
            bytes,
        });
    } else {
        drop(subjects);
        budget.release(bytes);
    }
    Ok(true)
}

/// The distinct canonical images of a bound's names in a tree whose bytes `budget` holds,
/// with those bytes. Returns `Ok(None)` when `budget` declines the tree.
#[allow(clippy::type_complexity)]
fn key_subject_tree<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    inds: &'a BTreeSet<Individual>,
    canon: Option<&'a super::index::CanonMap>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Option<(BTreeSet<&'a NamedIndividual>, usize)>, E> {
    let mut subjects: BTreeSet<&NamedIndividual> = BTreeSet::new();
    let mut tree_bytes = 0;
    for i in inds {
        poller.tick()?;
        let Individual::Named(i) = i else {
            unreachable!("named bound")
        };
        let i = canon.and_then(|c| c.get(i)).unwrap_or(i);
        if !subjects.contains(&i) {
            let bytes = btree_set_bytes::<&NamedIndividual>(subjects.len() + 1);
            if !budget.try_add(bytes - tree_bytes) {
                budget.release(tree_bytes);
                return Ok(None);
            }
            subjects.insert(i);
            tree_bytes = bytes;
        }
    }
    Ok(Some((subjects, tree_bytes)))
}

/// Counts the canonical subjects of one bound and releases the tree that counts them.
fn key_subject_count<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    inds: &'a BTreeSet<Individual>,
    canon: Option<&'a super::index::CanonMap>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Option<usize>, E> {
    let Some((subjects, tree_bytes)) = key_subject_tree(inds, canon, budget, poller)? else {
        return Ok(None);
    };
    let count = subjects.len();
    drop(subjects);
    budget.release(tree_bytes);
    Ok(Some(count))
}

/// Collects the subjects of one bound with the same canonical names as the key's full
/// value domain. The tree orders and deduplicates their representatives one at a time.
fn key_subjects<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    inds: &'a BTreeSet<Individual>,
    canon: Option<&'a super::index::CanonMap>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Option<(Vec<&'a NamedIndividual>, usize)>, E> {
    let Some((subjects, tree_bytes)) = key_subject_tree(inds, canon, budget, poller)? else {
        return Ok(None);
    };
    let Some(bytes) = subjects
        .len()
        .checked_mul(std::mem::size_of::<&NamedIndividual>())
    else {
        budget.release(tree_bytes);
        return Ok(None);
    };
    if !budget.try_add(bytes) {
        budget.release(tree_bytes);
        return Ok(None);
    }
    let mut sorted = Vec::with_capacity(subjects.len());
    for i in subjects {
        poller.tick()?;
        sorted.push(i);
    }
    budget.release(tree_bytes);
    Ok(Some((sorted, bytes)))
}

type KeyColumn<'a> = BTreeMap<DVal, KeyValue<'a>>;

/// Per-key data value alphabets shared across strongly connected components of
/// equivalent data properties so an equivalence clique of `N` key properties stores one
/// shared column instead of `N` copies.
struct KeyColumns<'a> {
    by_prop: BTreeMap<&'a DataProperty, usize>,
    cols: Vec<KeyColumn<'a>>,
}

impl<'a> KeyColumns<'a> {
    fn new() -> Self {
        Self {
            by_prop: BTreeMap::new(),
            cols: Vec::new(),
        }
    }

    fn get(&self, d: &DataProperty) -> &KeyColumn<'a> {
        &self.cols[self.by_prop[d]]
    }
}

struct KeyValue<'a> {
    literal: &'a Literal,
    holders: BTreeSet<&'a NamedIndividual>,
    /// Class restrictions and anonymous individuals can give the value to a name
    /// without a told assertion over that name.
    unrestricted: bool,
}

impl KeyValue<'_> {
    fn matches(&self, a: &NamedIndividual, b: &NamedIndividual, all_pairs: bool) -> bool {
        self.unrestricted
            || if all_pairs {
                self.holders.len() >= 2
            } else {
                self.holders.contains(a) && self.holders.contains(b)
            }
    }
}

#[derive(Clone, Copy)]
struct KeyPolarity {
    positive: bool,
    negative: bool,
}

impl KeyPolarity {
    const POSITIVE: Self = Self {
        positive: true,
        negative: false,
    };
    const NEGATIVE: Self = Self {
        positive: false,
        negative: true,
    };
    const BOTH: Self = Self {
        positive: true,
        negative: true,
    };

    fn flip(self) -> Self {
        Self {
            positive: self.negative,
            negative: self.positive,
        }
    }
}

fn insert_key_ref<'a, T: Ord, F: FnMut(usize) -> bool>(
    set: &mut BTreeSet<&'a T>,
    value: &'a T,
    budget: &mut PlanBudget<'_, F>,
) -> bool {
    set.contains(value)
        || (budget.try_add(
            btree_set_bytes::<&T>(set.len() + 1).saturating_sub(btree_set_bytes::<&T>(set.len())),
        ) && set.insert(value))
}

type KeySubEdges<'a> = BTreeMap<&'a DataProperty, BTreeSet<&'a DataProperty>>;

/// SCC-collapsed reverse reachability from every reachable data property `p` to the
/// distinct key-SCC column indices `col` with `p ⊑* key_scc(col)`.
struct KeyTargets<'a> {
    prop_scc: BTreeMap<&'a DataProperty, usize>,
    scc_cols: Vec<Vec<usize>>,
    scc_to_col: Vec<Option<usize>>,
    num_key_cols: usize,
}

impl<'a> KeyTargets<'a> {
    fn scc_of(&self, d: &DataProperty) -> Option<usize> {
        self.prop_scc.get(d).copied()
    }

    fn contains_key(&self, d: &DataProperty) -> bool {
        self.prop_scc.contains_key(d)
    }
}

fn insert_data_sub<'a, F: FnMut(usize) -> bool>(
    sub_edges: &mut KeySubEdges<'a>,
    sup: &'a DataProperty,
    sub: &'a DataProperty,
    budget: &mut PlanBudget<'_, F>,
) -> bool {
    if sup == sub {
        return true;
    }
    if !sub_edges.contains_key(sup) {
        let len = sub_edges.len();
        let bytes = btree_map_bytes::<&DataProperty, BTreeSet<&DataProperty>>(len + 1)
            .saturating_sub(btree_map_bytes::<&DataProperty, BTreeSet<&DataProperty>>(
                len,
            ));
        if !budget.try_add(bytes) {
            return false;
        }
        sub_edges.insert(sup, BTreeSet::new());
    }
    let set = sub_edges.get_mut(sup).expect("inserted above");
    insert_key_ref(set, sub, budget)
}

/// Collects actual data properties appearing in `HasKey` axioms during the initial scan.
fn collect_key_data_props<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    k: &'a AxiomKind,
    key_props: &mut BTreeSet<&'a DataProperty>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    if let AxiomKind::HasKey(_, _, ds) = k {
        for d in ds {
            poller.tick()?;
            if !insert_key_ref(key_props, d, budget) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Builds the reverse data-subproperty graph only when at least one `HasKey` axiom names
/// a data property.
fn build_key_sub_edges<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    axioms: &[&'a AxiomKind],
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Option<KeySubEdges<'a>>, E> {
    use AxiomKind as K;

    let mut sub_edges = KeySubEdges::new();
    for &k in axioms {
        poller.tick()?;
        if super::index::top_inclusion(k) {
            continue;
        }
        match k {
            K::SubDataPropertyOf(sub, sup) => {
                poller.tick()?;
                if !insert_data_sub(&mut sub_edges, sup, sub, budget) {
                    return Ok(None);
                }
            }
            K::EquivalentDataProperties(ds) if ds.len() >= 2 => {
                // A directed cycle preserves exact equivalence reachability with O(|ds|) edges.
                let mut iter = ds.iter();
                let first = iter.next().expect("len >= 2");
                let mut prev = first;
                for next in iter {
                    poller.tick()?;
                    if !insert_data_sub(&mut sub_edges, prev, next, budget) {
                        return Ok(None);
                    }
                    prev = next;
                }
                poller.tick()?;
                if !insert_data_sub(&mut sub_edges, prev, first, budget) {
                    return Ok(None);
                }
            }
            _ => {}
        }
    }
    Ok(Some(sub_edges))
}

fn push_budgeted_vec<T, F: FnMut(usize) -> bool>(
    v: &mut Vec<T>,
    value: T,
    tracked_bytes: &mut usize,
    budget: &mut PlanBudget<'_, F>,
) -> bool {
    let old_cap = v.capacity();
    if v.len() == old_cap {
        let next_cap = old_cap.saturating_mul(2).max(4);
        let Some(next_bytes) = next_cap.checked_mul(std::mem::size_of::<T>()) else {
            return false;
        };
        let add = next_bytes.saturating_sub(*tracked_bytes);
        if !budget.try_add(add) {
            return false;
        }
        v.reserve_exact(next_cap - v.len());
        *tracked_bytes = v.capacity().saturating_mul(std::mem::size_of::<T>());
    }
    v.push(value);
    true
}

/// Computes SCC-collapsed reverse reachability from every reachable data property `p` to
/// the distinct key-SCC columns with `p ⊑* key_scc`. Equivalent data properties collapse
/// into a single SCC so an `N`-property equivalence clique takes `O(N)` work and memory,
/// while general DAG reachability is bounded by [`KEY_REACH_VISITS_CAP`],
/// [`KEY_REACH_PAIRS_CAP`], and `budget` before growth.
fn build_key_targets<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    key_props: &BTreeSet<&'a DataProperty>,
    sub_edges: &KeySubEdges<'a>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Option<KeyTargets<'a>>, E> {
    let mut visits = 0usize;
    let mut tick_visit = |poller: &mut Poller<'_, E, P>| -> Result<bool, E> {
        poller.tick()?;
        visits += 1;
        Ok(visits <= KEY_REACH_VISITS_CAP)
    };

    // 1. Discover only the data properties reachable from `key_props` in `sub_edges`.
    let mut prop_id: BTreeMap<&'a DataProperty, usize> = BTreeMap::new();
    let mut verts: Vec<&'a DataProperty> = Vec::new();
    let mut verts_bytes = 0usize;
    let mut bfs_idx = 0usize;
    for &kp in key_props {
        if !tick_visit(poller)? {
            return Ok(None);
        }
        if !prop_id.contains_key(kp) {
            let len = prop_id.len();
            let add = btree_map_bytes::<&DataProperty, usize>(len + 1)
                .saturating_sub(btree_map_bytes::<&DataProperty, usize>(len));
            if !budget.try_add(add) || !push_budgeted_vec(&mut verts, kp, &mut verts_bytes, budget)
            {
                return Ok(None);
            }
            prop_id.insert(kp, len);
        }
    }
    while bfs_idx < verts.len() {
        let p = verts[bfs_idx];
        bfs_idx += 1;
        if !tick_visit(poller)? {
            return Ok(None);
        }
        if let Some(subs) = sub_edges.get(p) {
            for &sub in subs {
                if !tick_visit(poller)? {
                    return Ok(None);
                }
                if !prop_id.contains_key(sub) {
                    let len = prop_id.len();
                    let add = btree_map_bytes::<&DataProperty, usize>(len + 1)
                        .saturating_sub(btree_map_bytes::<&DataProperty, usize>(len));
                    if !budget.try_add(add)
                        || !push_budgeted_vec(&mut verts, sub, &mut verts_bytes, budget)
                    {
                        return Ok(None);
                    }
                    prop_id.insert(sub, len);
                }
            }
        }
    }
    let v_count = verts.len();

    // 2. Iterative Tarjan SCC over the reachable subgraph `0..v_count`.
    type SubIter<'b, 'a> = Option<std::collections::btree_set::Iter<'b, &'a DataProperty>>;
    let tarjan_bytes = v_count
        .checked_mul(
            std::mem::size_of::<u32>() * 2
                + std::mem::size_of::<bool>()
                + std::mem::size_of::<usize>() * 2
                + std::mem::size_of::<(usize, SubIter<'_, 'a>)>(),
        )
        .filter(|&b| budget.try_add(b));
    let Some(tarjan_bytes) = tarjan_bytes else {
        return Ok(None);
    };
    let mut index = vec![u32::MAX; v_count];
    let mut lowlink = vec![0u32; v_count];
    let mut on_stack = vec![false; v_count];
    let mut tarjan_stack: Vec<usize> = Vec::with_capacity(v_count);
    let mut scc_of = vec![usize::MAX; v_count];
    let mut dfs_stack: Vec<(usize, SubIter<'_, 'a>)> = Vec::with_capacity(v_count);
    let mut next_index = 0u32;
    let mut num_sccs = 0usize;

    for start in 0..v_count {
        if index[start] != u32::MAX {
            continue;
        }
        index[start] = next_index;
        lowlink[start] = next_index;
        next_index += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        dfs_stack.push((start, sub_edges.get(verts[start]).map(BTreeSet::iter)));
        while let Some((u, iter_opt)) = dfs_stack.last_mut() {
            if !tick_visit(poller)? {
                return Ok(None);
            }
            if let Some(&next_prop) = iter_opt.as_mut().and_then(Iterator::next) {
                let v = prop_id[next_prop];
                if index[v] == u32::MAX {
                    index[v] = next_index;
                    lowlink[v] = next_index;
                    next_index += 1;
                    tarjan_stack.push(v);
                    on_stack[v] = true;
                    let it = sub_edges.get(verts[v]).map(BTreeSet::iter);
                    dfs_stack.push((v, it));
                } else if on_stack[v] {
                    lowlink[*u] = lowlink[*u].min(index[v]);
                }
            } else {
                let (u, _) = dfs_stack.pop().expect("non-empty dfs stack");
                if lowlink[u] == index[u] {
                    let scc_id = num_sccs;
                    num_sccs += 1;
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        scc_of[w] = scc_id;
                        if w == u {
                            break;
                        }
                    }
                }
                if let Some(&(parent, _)) = dfs_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[u]);
                }
            }
        }
    }
    drop((index, lowlink, on_stack, tarjan_stack, dfs_stack));
    let scc_of_bytes = v_count.saturating_mul(std::mem::size_of::<usize>());
    budget.release(tarjan_bytes.saturating_sub(scc_of_bytes));

    // 3. Build condensed SCC DAG edges (deduplicated).
    let Some(scc_edges_hdr) = num_sccs.checked_mul(std::mem::size_of::<Vec<usize>>()) else {
        return Ok(None);
    };
    if !budget.try_add(scc_edges_hdr) {
        return Ok(None);
    }
    let mut scc_edges: Vec<Vec<usize>> = vec![Vec::new(); num_sccs];
    let mut scc_edges_elem_bytes = 0usize;
    for (u, &p) in verts.iter().enumerate() {
        let cu = scc_of[u];
        if let Some(subs) = sub_edges.get(p) {
            for &sub in subs {
                if !tick_visit(poller)? {
                    return Ok(None);
                }
                let cv = scc_of[prop_id[sub]];
                if cu != cv {
                    let row = &mut scc_edges[cu];
                    let old_cap = row.capacity();
                    if row.len() == old_cap {
                        let next_cap = old_cap.saturating_mul(2).max(4);
                        let Some(add) = next_cap
                            .saturating_sub(old_cap)
                            .checked_mul(std::mem::size_of::<usize>())
                        else {
                            return Ok(None);
                        };
                        if !budget.try_add(add) {
                            return Ok(None);
                        }
                        row.reserve_exact(next_cap - row.len());
                        scc_edges_elem_bytes = scc_edges_elem_bytes.saturating_add(
                            row.capacity()
                                .saturating_sub(old_cap)
                                .saturating_mul(std::mem::size_of::<usize>()),
                        );
                    }
                    row.push(cv);
                }
            }
        }
    }
    for row in &mut scc_edges {
        if row.len() > 1 {
            row.sort_unstable();
            row.dedup();
        }
    }
    drop(verts);
    budget.release(verts_bytes);

    // 4. Map each key SCC to a single shared column index.
    let Some(scc_to_col_bytes) = num_sccs.checked_mul(std::mem::size_of::<Option<usize>>()) else {
        return Ok(None);
    };
    let Some(scc_cols_hdr) = num_sccs.checked_mul(std::mem::size_of::<Vec<usize>>()) else {
        return Ok(None);
    };
    let Some(bfs_scratch_bytes) = num_sccs.checked_mul(std::mem::size_of::<usize>() * 2) else {
        return Ok(None);
    };
    if !budget.try_add(
        scc_to_col_bytes
            .saturating_add(scc_cols_hdr)
            .saturating_add(bfs_scratch_bytes),
    ) {
        return Ok(None);
    }
    let mut scc_to_col: Vec<Option<usize>> = vec![None; num_sccs];
    let mut key_sccs: Vec<usize> = Vec::new();
    let mut key_sccs_bytes = 0usize;
    for &kp in key_props {
        if !tick_visit(poller)? {
            return Ok(None);
        }
        let scc = scc_of[prop_id[kp]];
        if scc_to_col[scc].is_none() {
            let col = key_sccs.len();
            if !push_budgeted_vec(&mut key_sccs, scc, &mut key_sccs_bytes, budget) {
                return Ok(None);
            }
            scc_to_col[scc] = Some(col);
        }
    }
    let num_key_cols = key_sccs.len();

    // 5. Reverse reachability over the condensed SCC DAG with work & pair caps.
    let mut scc_cols: Vec<Vec<usize>> = vec![Vec::new(); num_sccs];
    let mut seen_mark = vec![usize::MAX; num_sccs];
    let mut stack: Vec<usize> = Vec::with_capacity(num_sccs);
    let mut total_pairs = 0usize;
    for (col_idx, &start_scc) in key_sccs.iter().enumerate() {
        if !tick_visit(poller)? {
            return Ok(None);
        }
        seen_mark[start_scc] = col_idx;
        stack.clear();
        stack.push(start_scc);
        while let Some(c) = stack.pop() {
            if !tick_visit(poller)? {
                return Ok(None);
            }
            total_pairs += 1;
            if total_pairs > KEY_REACH_PAIRS_CAP {
                return Ok(None);
            }
            let list = &mut scc_cols[c];
            let old_cap = list.capacity();
            if list.len() == old_cap {
                let next_cap = old_cap.saturating_mul(2).max(1);
                let Some(add) = next_cap
                    .saturating_sub(old_cap)
                    .checked_mul(std::mem::size_of::<usize>())
                else {
                    return Ok(None);
                };
                if !budget.try_add(add) {
                    return Ok(None);
                }
                list.reserve_exact(next_cap - list.len());
            }
            list.push(col_idx);

            for &next_c in &scc_edges[c] {
                if !tick_visit(poller)? {
                    return Ok(None);
                }
                if seen_mark[next_c] != col_idx {
                    seen_mark[next_c] = col_idx;
                    stack.push(next_c);
                }
            }
        }
    }

    // 6. Remap `prop_id` in place to SCC ids and release all temporary traversal scratch.
    for id in prop_id.values_mut() {
        *id = scc_of[*id];
    }
    drop((scc_of, scc_edges, key_sccs, seen_mark, stack));
    budget.release(
        scc_of_bytes
            .saturating_add(scc_edges_hdr)
            .saturating_add(scc_edges_elem_bytes)
            .saturating_add(key_sccs_bytes)
            .saturating_add(bfs_scratch_bytes),
    );
    Ok(Some(KeyTargets {
        prop_scc: prop_id,
        scc_cols,
        scc_to_col,
        num_key_cols,
    }))
}

struct KeyDistState<'a> {
    columns: KeyColumns<'a>,
    /// Per-SCC staged values for SCCs that fan out to more than one key column,
    /// deduplicating repeated `(scc, parsed_value)` occurrences before distribution.
    staged: BTreeMap<usize, KeyColumn<'a>>,
    staged_bytes: usize,
    dist_work: usize,
}

/// Builds the finite value alphabet of every data key property in a single pass over
/// `axioms`. Restricting a key property and its subproperties to those values preserves
/// positive existential and minimum restrictions, and can only weaken conditions on the
/// left that test for general existentials. Deletion also preserves ranges, domains,
/// functionality and negative assertions.
fn build_key_columns<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    targets: &KeyTargets<'a>,
    key_props: &BTreeSet<&'a DataProperty>,
    axioms: &[&'a AxiomKind],
    canon: Option<&'a super::index::CanonMap>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Option<KeyColumns<'a>>, E> {
    use AxiomKind as K;
    use KeyPolarity as Pol;

    let Some(cols_bytes) = targets
        .num_key_cols
        .checked_mul(std::mem::size_of::<KeyColumn<'_>>())
    else {
        return Ok(None);
    };
    if !budget.try_add(cols_bytes) {
        return Ok(None);
    }
    let mut by_prop: BTreeMap<&'a DataProperty, usize> = BTreeMap::new();
    for &d in key_props {
        poller.tick()?;
        let len = by_prop.len();
        let bytes = btree_map_bytes::<&DataProperty, usize>(len + 1)
            .saturating_sub(btree_map_bytes::<&DataProperty, usize>(len));
        if !budget.try_add(bytes) {
            return Ok(None);
        }
        let scc = targets.prop_scc[d];
        let col = targets.scc_to_col[scc].expect("key property SCC has column");
        by_prop.insert(d, col);
    }
    let mut state = KeyDistState {
        columns: KeyColumns {
            by_prop,
            cols: (0..targets.num_key_cols)
                .map(|_| KeyColumn::new())
                .collect(),
        },
        staged: BTreeMap::new(),
        staged_bytes: 0,
        dist_work: 0,
    };

    for &k in axioms {
        poller.tick()?;
        let mut visit = |c, pol| key_ce_values(c, pol, targets, &mut state, budget, poller);
        let fits = match k {
            K::SubClassOf(a, b) => visit(a, Pol::NEGATIVE)? && visit(b, Pol::POSITIVE)?,
            K::EquivalentClasses(cs) => {
                let mut fits = true;
                for c in cs {
                    if !visit(c, Pol::BOTH)? {
                        fits = false;
                        break;
                    }
                }
                fits
            }
            K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
                let pol = if matches!(k, K::DisjointUnion(..)) {
                    Pol::BOTH
                } else {
                    Pol::NEGATIVE
                };
                let mut fits = true;
                for c in cs {
                    if !visit(c, pol)? {
                        fits = false;
                        break;
                    }
                }
                fits
            }
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::ClassAssertion(c, _) => visit(c, Pol::POSITIVE)?,
            K::HasKey(c, _, _) => visit(c, Pol::NEGATIVE)?,
            K::DataPropertyAssertion(d, a, v) => {
                if let Some(scc) = targets.scc_of(d) {
                    let holder = match a {
                        Individual::Named(a) => Some(canon.and_then(|m| m.get(a)).unwrap_or(a)),
                        Individual::Anonymous(_) => None,
                    };
                    add_key_value_for_scc(&mut state, targets, scc, v, holder, budget)
                } else {
                    true
                }
            }
            _ => true,
        };
        if !fits {
            return Ok(None);
        }
    }

    // Distribute deduplicated per-SCC values across their target key columns under a
    // bounded work cap, parsing each literal at most once and never reparsing per column.
    let staged = std::mem::take(&mut state.staged);
    for (scc, col_map) in staged {
        let cols = &targets.scc_cols[scc];
        for (value, group) in col_map {
            let val_bytes = value.bytes().saturating_mul(2);
            for &col_idx in cols {
                poller.tick()?;
                state.dist_work += 1;
                if state.dist_work > KEY_VALUE_DIST_WORK_CAP {
                    return Ok(None);
                }
                let target_col = &mut state.columns.cols[col_idx];
                if let Some(existing) = target_col.get_mut(&value) {
                    if group.unrestricted {
                        existing.unrestricted = true;
                    } else if !existing.unrestricted {
                        for &h in &group.holders {
                            poller.tick()?;
                            state.dist_work += 1;
                            if state.dist_work > KEY_VALUE_DIST_WORK_CAP {
                                return Ok(None);
                            }
                            if !insert_key_ref(&mut existing.holders, h, budget) {
                                return Ok(None);
                            }
                        }
                    }
                } else {
                    let tree = btree_map_bytes::<DVal, KeyValue<'_>>(target_col.len() + 1)
                        .saturating_sub(btree_map_bytes::<DVal, KeyValue<'_>>(target_col.len()));
                    if !budget.try_add(tree.saturating_add(val_bytes)) {
                        return Ok(None);
                    }
                    let mut new_group = KeyValue {
                        literal: group.literal,
                        unrestricted: group.unrestricted,
                        holders: BTreeSet::new(),
                    };
                    if !group.unrestricted {
                        for &h in &group.holders {
                            poller.tick()?;
                            state.dist_work += 1;
                            if state.dist_work > KEY_VALUE_DIST_WORK_CAP {
                                return Ok(None);
                            }
                            if !insert_key_ref(&mut new_group.holders, h, budget) {
                                return Ok(None);
                            }
                        }
                    }
                    target_col.insert(value.clone(), new_group);
                }
            }
        }
    }
    budget.release(state.staged_bytes);
    Ok(Some(state.columns))
}

fn add_key_value_for_scc<'a, F: FnMut(usize) -> bool>(
    state: &mut KeyDistState<'a>,
    targets: &KeyTargets<'a>,
    scc: usize,
    literal: &'a Literal,
    holder: Option<&'a NamedIndividual>,
    budget: &mut PlanBudget<'_, F>,
) -> bool {
    let cols = &targets.scc_cols[scc];
    if cols.is_empty() {
        return true;
    }
    state.dist_work += 1;
    if state.dist_work > KEY_VALUE_DIST_WORK_CAP {
        return false;
    }
    if cols.len() == 1 {
        return add_key_value(
            &mut state.columns.cols[cols[0]],
            literal,
            holder,
            budget,
            None,
        );
    }
    if !state.staged.contains_key(&scc) {
        let len = state.staged.len();
        let add = btree_map_bytes::<usize, KeyColumn<'_>>(len + 1)
            .saturating_sub(btree_map_bytes::<usize, KeyColumn<'_>>(len));
        if !budget.try_add(add) {
            return false;
        }
        state.staged_bytes = state.staged_bytes.saturating_add(add);
        state.staged.insert(scc, KeyColumn::new());
    }
    let staged_col = state.staged.get_mut(&scc).expect("inserted above");
    add_key_value(
        staged_col,
        literal,
        holder,
        budget,
        Some(&mut state.staged_bytes),
    )
}

fn add_key_value<'a, F: FnMut(usize) -> bool>(
    values: &mut KeyColumn<'a>,
    literal: &'a Literal,
    holder: Option<&'a NamedIndividual>,
    budget: &mut PlanBudget<'_, F>,
    tracked: Option<&mut usize>,
) -> bool {
    // Parsing a rational or time also holds intermediate integers and strings.
    let Some(scratch) = lit_retained_bytes(literal)
        .checked_mul(64)
        .and_then(|n| n.checked_add(4096))
    else {
        return false;
    };
    if !budget.try_add(scratch) {
        return false;
    }
    let Ok(value) = value::of_literal(literal) else {
        return false;
    };
    if let Some(group) = values.get_mut(&value) {
        drop(value);
        budget.release(scratch);
        if group.unrestricted {
            return true;
        }
        if let Some(holder) = holder {
            if group.holders.contains(holder) {
                return true;
            }
            let h_add = btree_set_bytes::<&NamedIndividual>(group.holders.len() + 1)
                .saturating_sub(btree_set_bytes::<&NamedIndividual>(group.holders.len()));
            if !budget.try_add(h_add) {
                return false;
            }
            group.holders.insert(holder);
            if let Some(t) = tracked {
                *t = t.saturating_add(h_add);
            }
            return true;
        }
        group.unrestricted = true;
    } else {
        let tree = btree_map_bytes::<DVal, KeyValue<'_>>(values.len() + 1)
            .saturating_sub(btree_map_bytes::<DVal, KeyValue<'_>>(values.len()));
        if !budget.try_add(tree) {
            return false;
        }
        let mut group = KeyValue {
            literal,
            unrestricted: holder.is_none(),
            holders: BTreeSet::new(),
        };
        let mut h_add = 0usize;
        if let Some(holder) = holder {
            h_add = btree_set_bytes::<&NamedIndividual>(1)
                .saturating_sub(btree_set_bytes::<&NamedIndividual>(0));
            if !budget.try_add(h_add) {
                return false;
            }
            group.holders.insert(holder);
        }
        let kept = value.bytes().saturating_mul(2).min(scratch);
        values.insert(value, group);
        budget.release(scratch - kept);
        if let Some(t) = tracked {
            *t = t
                .saturating_add(tree)
                .saturating_add(h_add)
                .saturating_add(kept);
        }
    }
    true
}

fn key_ce_values<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    c: &'a ClassExpression,
    pol: KeyPolarity,
    targets: &KeyTargets<'a>,
    state: &mut KeyDistState<'a>,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    use ClassExpression as C;

    poller.tick()?;
    let (scc, qualifier) = match c {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for child in cs {
                if !key_ce_values(child, pol, targets, state, budget, poller)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        C::ObjectComplementOf(child) | C::ObjectMaxCardinality(_, _, Some(child)) => {
            return key_ce_values(child, pol.flip(), targets, state, budget, poller);
        }
        C::ObjectSomeValuesFrom(_, child)
        | C::ObjectAllValuesFrom(_, child)
        | C::ObjectMinCardinality(1.., _, Some(child)) => {
            return key_ce_values(child, pol, targets, state, budget, poller);
        }
        C::ObjectExactCardinality(_, _, Some(child)) => {
            return key_ce_values(child, KeyPolarity::BOTH, targets, state, budget, poller);
        }
        C::DataSomeValuesFrom(ds, r) | C::DataAllValuesFrom(ds, r) => {
            let mut relevant = None;
            for d in ds {
                poller.tick()?;
                if let Some(scc) = targets.scc_of(d) {
                    relevant = Some(scc);
                    break;
                }
            }
            let Some(scc) = relevant else {
                return Ok(true);
            };
            if ds.len() != 1 {
                return Ok(false);
            }
            if matches!(c, C::DataAllValuesFrom(..)) {
                return Ok(!pol.negative);
            }
            if !pol.positive {
                return Ok(true);
            }
            (scc, Some(r))
        }
        C::DataMinCardinality(1.., d, r) if pol.positive => {
            let Some(scc) = targets.scc_of(d) else {
                return Ok(true);
            };
            (scc, r.as_ref())
        }
        C::DataMaxCardinality(_, d, _) | C::DataExactCardinality(0, d, _)
            if targets.contains_key(d) =>
        {
            return Ok(!pol.negative);
        }
        C::DataExactCardinality(1.., d, _) if targets.contains_key(d) => return Ok(false),
        C::DataHasValue(d, v) if pol.positive => {
            let Some(scc) = targets.scc_of(d) else {
                return Ok(true);
            };
            return Ok(add_key_value_for_scc(state, targets, scc, v, None, budget));
        }
        _ => return Ok(true),
    };
    match qualifier {
        Some(DataRange::OneOf(vs)) if vs.len() == 1 => Ok(add_key_value_for_scc(
            state,
            targets,
            scc,
            vs.first().expect("singleton"),
            None,
            budget,
        )),
        _ => Ok(false),
    }
}

struct KeyExpansion<'a, 'b> {
    properties: &'a BTreeSet<DataProperty>,
    columns: &'b KeyColumns<'a>,
    /// The pairs for a told-only data key, or all pairs for a general reduction.
    pairs: Option<BTreeSet<(usize, usize)>>,
    data_rows: usize,
}

impl<'a, 'b> KeyExpansion<'a, 'b> {
    fn plan<E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
        properties: &'a BTreeSet<DataProperty>,
        columns: &'b KeyColumns<'a>,
        subjects: &[&NamedIndividual],
        no_object_roles: bool,
        cap: usize,
        budget: &mut PlanBudget<'_, F>,
        poller: &mut Poller<'_, E, P>,
    ) -> Result<Option<Self>, E> {
        let mut plan = Self {
            properties,
            columns,
            pairs: None,
            data_rows: 0,
        };
        if properties.is_empty() || subjects.len() < 2 {
            return Ok(Some(plan));
        }

        let mut marks_per_pair = 0usize;
        let mut told_only = no_object_roles && properties.len() == 1;
        for d in properties {
            poller.tick()?;
            let mut count = 0usize;
            for v in columns.get(d).values() {
                poller.tick()?;
                told_only &= !v.unrestricted;
                if v.unrestricted || v.holders.len() >= 2 {
                    count += 1;
                }
            }
            if count == 0 {
                // This property can have no shared value on distinct elements.
                plan.pairs = Some(BTreeSet::new());
                return Ok(Some(plan));
            }
            let Some(total) = marks_per_pair.checked_add(count) else {
                return Ok(None);
            };
            marks_per_pair = total;
        }
        if !told_only {
            let Some(rows) = pair_count(subjects.len())
                .and_then(|pairs| marks_per_pair.checked_add(1)?.checked_mul(pairs))
                .filter(|rows| *rows <= cap)
            else {
                return Ok(None);
            };
            plan.data_rows = rows;
            return Ok(Some(plan));
        }

        // A one-property data key can compare the original named holders. In
        // the model restricted to told edges, an equal name inherits its told
        // holder's membership in the key class. Mixed and multi-property keys
        // need all pairs because different aliases can supply different columns.
        let d = properties.first().expect("one property");
        let mut pairs = BTreeSet::new();
        let mut reads = 0usize;
        for v in columns.get(d).values() {
            poller.tick()?;
            if v.holders.len() < 2 {
                continue;
            }
            for &a in &v.holders {
                poller.tick()?;
                let Ok(i) = subjects.binary_search(&a) else {
                    // A name outside a finite key bound can equal one inside it.
                    // Use all bounded pairs when a told holder is outside the bound.
                    let Some(rows) = pair_count(subjects.len())
                        .and_then(|n| marks_per_pair.checked_add(1)?.checked_mul(n))
                        .filter(|rows| *rows <= cap)
                    else {
                        return Ok(None);
                    };
                    budget.release(btree_set_bytes::<(usize, usize)>(pairs.len()));
                    plan.data_rows = rows;
                    return Ok(Some(plan));
                };
                for &b in v.holders.range::<NamedIndividual, _>((
                    std::ops::Bound::Excluded(a),
                    std::ops::Bound::Unbounded,
                )) {
                    poller.tick()?;
                    reads += 1;
                    if reads > KEY_AXIOMS {
                        return Ok(None);
                    }
                    let Ok(j) = subjects.binary_search(&b) else {
                        // The outer loop handles holders outside the bound.
                        continue;
                    };
                    let mut rows = 1;
                    if !pairs.contains(&(i, j)) {
                        let n = pairs.len();
                        if !budget.try_add(
                            btree_set_bytes::<(usize, usize)>(n + 1)
                                .saturating_sub(btree_set_bytes::<(usize, usize)>(n)),
                        ) {
                            return Ok(None);
                        }
                        pairs.insert((i, j));
                        rows += 1;
                    }
                    let Some(total) = plan.data_rows.checked_add(rows).filter(|&x| x <= cap) else {
                        return Ok(None);
                    };
                    plan.data_rows = total;
                }
            }
        }
        plan.pairs = Some(pairs);
        Ok(Some(plan))
    }
}

fn pair_count(n: usize) -> Option<usize> {
    Some(n.checked_mul(n.saturating_sub(1))? / 2)
}

/// The factored encoding's inclusions, `n` markers and `m + 1` inclusions per subject.
fn factored_key_count(subjects: usize, values: usize, roles: usize) -> Option<usize> {
    if subjects < 2 {
        return Some(0);
    }
    values.checked_add(subjects.checked_mul(roles.checked_add(1)?)?)
}

fn object_key_axiom_count(subjects: usize, values: usize, roles: usize) -> Option<usize> {
    if subjects < 2 {
        return Some(0);
    }
    let pairs = pair_count(subjects)?;
    if pairs == 0 {
        return Some(0);
    }
    roles
        .checked_mul(subjects - 1)?
        .checked_add(pairs.checked_mul(roles.checked_mul(values)?.checked_add(1)?)?)
}

fn key_axiom_count(
    subjects: usize,
    values: usize,
    roles: usize,
    data: &KeyExpansion<'_, '_>,
) -> Option<usize> {
    if subjects < 2 {
        return Some(0);
    }
    let pairs = match &data.pairs {
        Some(pairs) => pairs.len(),
        None => pair_count(subjects)?,
    };
    if pairs == 0 {
        return Some(0);
    }
    roles
        .checked_mul(subjects - 1)?
        .checked_add(pairs.checked_mul(roles.checked_mul(values)?.checked_add(1)?)?)?
        .checked_add(data.data_rows)
}

/// The rewriting of the axioms for a rooted run, or `None` when no axiom needs it, when
/// the ontology has no axiom that needs case analysis, which the Horn rules take, when
/// something keeps Tier D from it anyway, or when an axiom has no reduction or the keys'
/// reductions pass the bound. `memory` is the run's memory budget. When `canon` is given,
/// key subjects and object-key values range over the distinct canonical images of the
/// original named signature.
#[cfg(test)]
pub fn plan(
    axioms: &[&AxiomKind],
    memory: Option<usize>,
    canon: Option<&super::index::CanonMap>,
) -> Option<Reduction> {
    match plan_budgeted(
        axioms,
        memory,
        canon,
        0,
        &mut || Ok::<(), ()>(()),
        &mut |_| true,
    ) {
        Ok(Plan::Ready(red)) => Some(red),
        _ => None,
    }
}

/// Plans item 805 reductions with per-entity/per-operand cooperative polling and exact
/// memory pre-admission against `live_base` (including any live merge partition and
/// canonical map) without allocating uncharged scratch signatures or intermediate
/// rewritten buffers.
#[cfg(test)]
pub fn plan_budgeted<'a, E>(
    axioms: &[&'a AxiomKind],
    memory: Option<usize>,
    canon: Option<&'a super::index::CanonMap>,
    live_base: usize,
    poll: &mut impl FnMut() -> Result<(), E>,
    admit: &mut impl FnMut(usize) -> bool,
) -> Result<Plan, E> {
    plan_budgeted_for_data(axioms, memory, canon, live_base, poll, admit, false)
}

pub fn plan_budgeted_for_data<'a, E>(
    axioms: &[&'a AxiomKind],
    memory: Option<usize>,
    canon: Option<&'a super::index::CanonMap>,
    live_base: usize,
    poll: &mut impl FnMut() -> Result<(), E>,
    admit: &mut impl FnMut(usize) -> bool,
    allow_data: bool,
) -> Result<Plan, E> {
    #[cfg(test)]
    let encoding = KEY_ENCODING_TEST.with(|encoding| encoding.get());
    #[cfg(not(test))]
    let encoding = KeyEncoding::Auto;
    plan_keyed(
        axioms, memory, canon, live_base, poll, admit, allow_data, encoding,
    )
}

#[cfg(test)]
thread_local! {
    static KEY_ENCODING_TEST: std::cell::Cell<KeyEncoding> =
        const { std::cell::Cell::new(KeyEncoding::Auto) };
}

#[cfg(test)]
pub(super) fn with_key_encoding<T>(encoding: KeyEncoding, run: impl FnOnce() -> T) -> T {
    struct Restore(KeyEncoding);
    impl Drop for Restore {
        fn drop(&mut self) {
            KEY_ENCODING_TEST.with(|encoding| encoding.set(self.0));
        }
    }
    let _restore = Restore(KEY_ENCODING_TEST.with(|test| test.replace(encoding)));
    run()
}

/// How a plan encodes its object keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyEncoding {
    /// Pair encoding while every key's pair encoding fits, and factoring by savings after.
    Auto,
    /// Pair encoding for every key.
    #[cfg(test)]
    Pair,
    /// Factored encoding for every object-only key.
    Factored,
}

/// The inclusions of one key under each encoding, `None` past `usize`, and its choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyCost {
    /// the key axiom's position, whose axiom breaks ties between equal savings
    at: usize,
    pair: Option<usize>,
    factored: Option<usize>,
    /// whether the key is object-only and eligible for the factored encoding
    can_factor: bool,
    use_factored: bool,
}

impl KeyCost {
    fn object(at: usize, subjects: usize, values: usize, roles: usize) -> Self {
        KeyCost {
            at,
            pair: object_key_axiom_count(subjects, values, roles),
            factored: factored_key_count(subjects, values, roles),
            can_factor: true,
            use_factored: false,
        }
    }

    fn data(at: usize, pair: Option<usize>) -> Self {
        KeyCost {
            at,
            pair,
            factored: pair,
            can_factor: false,
            use_factored: false,
        }
    }

    fn chosen(&self) -> Option<usize> {
        if self.use_factored {
            self.factored
        } else {
            self.pair
        }
    }

    /// The inclusions that moving this pair key to factoring saves.
    fn saving(&self) -> Option<usize> {
        if !self.can_factor {
            return None;
        }
        let factored = self.factored?;
        match self.pair {
            None => Some(usize::MAX - factored),
            Some(pair) => pair.checked_sub(factored).filter(|&s| s > 0),
        }
    }
}

/// Calls `each` with the counts of every key, over the subjects of its selected bound
/// when one applies, and stops when `each` returns `false`. Returns `Ok(false)` when
/// `each` stops the scan or `budget` declines a key's subject list or data expansion.
#[allow(clippy::too_many_arguments)]
fn key_costs_polled<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    axioms: &[&'a AxiomKind],
    bounds: &KeyBounds<'a>,
    columns: &KeyColumns<'a>,
    canon: Option<&'a super::index::CanonMap>,
    inds: &[&'a NamedIndividual],
    limit: usize,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
    mut each: impl FnMut(KeyCost) -> bool,
) -> Result<bool, E> {
    let n = inds.len();
    for (i, &k) in axioms.iter().enumerate() {
        poller.tick()?;
        let AxiomKind::HasKey(c, ops, ds) = k else {
            continue;
        };
        if ops.is_empty() && ds.is_empty() {
            continue;
        }
        let selected = match select_key_bound(c, axioms, bounds, canon, budget, poller)? {
            Err(()) => return Ok(false),
            Ok(selected) => selected,
        };
        let subjects_slice: &[&'a NamedIndividual] = match &selected {
            Some(sel) if sel.subjects.len() < n => &sel.subjects,
            _ => inds,
        };
        let cost = if ds.is_empty() {
            KeyCost::object(i, subjects_slice.len(), n, ops.len())
        } else {
            let pair_base = budget.held;
            let planned = KeyExpansion::plan(
                ds,
                columns,
                subjects_slice,
                ops.is_empty(),
                limit,
                budget,
                poller,
            )?;
            let pairs_bytes = budget.held - pair_base;
            let Some(data_key) = planned else {
                if let Some(sel) = selected {
                    drop(sel.subjects);
                    budget.release(sel.bytes);
                }
                return Ok(false);
            };
            let pair = key_axiom_count(subjects_slice.len(), n, ops.len(), &data_key);
            drop(data_key);
            budget.release(pairs_bytes);
            KeyCost::data(i, pair)
        };
        if let Some(sel) = selected {
            drop(sel.subjects);
            budget.release(sel.bytes);
        }
        if !each(cost) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Admits and fills the count table of a mixed choice. Returns `Ok(None)` when `budget`
/// declines the table or a key's subject list.
#[allow(clippy::too_many_arguments)]
fn key_table_polled<'a, E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    axioms: &[&'a AxiomKind],
    bounds: &KeyBounds<'a>,
    columns: &KeyColumns<'a>,
    canon: Option<&'a super::index::CanonMap>,
    inds: &[&'a NamedIndividual],
    limit: usize,
    key_count: usize,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<Option<(Vec<KeyCost>, usize)>, E> {
    let Some(bytes) = key_count.checked_mul(std::mem::size_of::<KeyCost>()) else {
        return Ok(None);
    };
    if !budget.try_add(bytes) {
        return Ok(None);
    }
    let mut costs = Vec::with_capacity(key_count);
    if !key_costs_polled(
        axioms,
        bounds,
        columns,
        canon,
        inds,
        limit,
        budget,
        poller,
        |cost| {
            costs.push(cost);
            true
        },
    )? {
        drop(costs);
        budget.release(bytes);
        return Ok(None);
    }
    Ok(Some((costs, bytes)))
}

/// A count as a weight that a sum of `usize` weights cannot overflow, with `None` above
/// every count.
fn key_weight(count: Option<usize>) -> u128 {
    count.map_or(usize::MAX as u128 + 1, |c| c as u128)
}

/// Chooses an encoding for each key so that the keys' total fits `limit`. Returns
/// `Ok(false)` when no allowed choice fits or `budget` declines the scratch order. Moves go
/// to the largest savings first, and equal savings go to the structurally smaller key
/// axiom in `axioms`, so the choice does not depend on the order of the axioms.
fn choose_key_encodings<E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    costs: &mut [KeyCost],
    axioms: &[&AxiomKind],
    encoding: KeyEncoding,
    limit: usize,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    let limit = limit as u128;
    let mut total = 0u128;
    let mut floor = 0u128;
    for cost in costs.iter_mut() {
        poller.tick()?;
        cost.use_factored = cost.can_factor && encoding == KeyEncoding::Factored;
        total += key_weight(cost.chosen());
        floor += key_weight(cost.pair).min(key_weight(cost.factored));
    }
    if total <= limit || encoding != KeyEncoding::Auto {
        return Ok(total <= limit);
    }
    // Moving every key that saves inclusions reaches the floor, so a floor past the limit
    // declines before the order is made.
    if floor > limit {
        return Ok(false);
    }
    let mut moves = 0usize;
    for cost in costs.iter() {
        poller.tick()?;
        moves += usize::from(cost.saving().is_some());
    }
    // the order and the merge buffer of its sort
    let Some(bytes) = moves.checked_mul(2 * std::mem::size_of::<usize>()) else {
        return Ok(false);
    };
    if !budget.try_add(bytes) {
        return Ok(false);
    }
    let mut order = Vec::with_capacity(moves);
    for (i, cost) in costs.iter().enumerate() {
        poller.tick()?;
        if cost.saving().is_some() {
            order.push(i);
        }
    }
    let mut scratch = vec![0usize; moves];
    let precedes = |a: usize, b: usize, poller: &mut Poller<'_, E, P>| -> Result<bool, E> {
        let (x, y) = (&costs[a], &costs[b]);
        let mut order = y.saving().cmp(&x.saving());
        if order.is_eq() {
            order = cmp_axiom_polled(axioms[x.at], axioms[y.at], poller)?;
        }
        Ok(order.then(x.at.cmp(&y.at)).is_lt())
    };
    sort_polled(&mut order, &mut scratch, precedes, poller)?;
    drop(scratch);
    for i in order.iter().copied() {
        poller.tick()?;
        if total <= limit {
            break;
        }
        costs[i].use_factored = true;
        total = total - key_weight(costs[i].pair) + key_weight(costs[i].factored);
    }
    drop(order);
    budget.release(bytes);
    Ok(total <= limit)
}

/// Sorts `items` stably by `precedes` with a bottom-up merge through `scratch`, which has
/// the same length, polling once per comparison and passing the poller to `precedes`.
fn sort_polled<'p, E, P: FnMut() -> Result<(), E>>(
    items: &mut [usize],
    scratch: &mut [usize],
    mut precedes: impl FnMut(usize, usize, &mut Poller<'p, E, P>) -> Result<bool, E>,
    poller: &mut Poller<'p, E, P>,
) -> Result<(), E> {
    let len = items.len();
    debug_assert_eq!(scratch.len(), len);
    let mut width = 1;
    while width < len {
        let mut start = 0;
        while start < len {
            let mid = (start + width).min(len);
            let end = (start + 2 * width).min(len);
            let (mut a, mut b, mut out) = (start, mid, start);
            while a < mid && b < end {
                poller.tick()?;
                if precedes(items[b], items[a], poller)? {
                    scratch[out] = items[b];
                    b += 1;
                } else {
                    scratch[out] = items[a];
                    a += 1;
                }
                out += 1;
            }
            scratch[out..out + (mid - a)].copy_from_slice(&items[a..mid]);
            out += mid - a;
            scratch[out..out + (end - b)].copy_from_slice(&items[b..end]);
            start = end;
        }
        items.copy_from_slice(scratch);
        width *= 2;
    }
    Ok(())
}

#[cfg(test)]
fn plan_with_keys<'a, E>(
    axioms: &[&'a AxiomKind],
    memory: Option<usize>,
    canon: Option<&'a super::index::CanonMap>,
    live_base: usize,
    poll: &mut impl FnMut() -> Result<(), E>,
    admit: &mut impl FnMut(usize) -> bool,
    encoding: KeyEncoding,
) -> Result<Plan, E> {
    plan_keyed(
        axioms, memory, canon, live_base, poll, admit, false, encoding,
    )
}

/// The factored encoding of items 1522 and 1545 covers object keys only, so a key with
/// data properties takes the pair encoding of item 1385 whatever `encoding` says.
#[allow(clippy::too_many_arguments)]
fn plan_keyed<'a, E>(
    axioms: &[&'a AxiomKind],
    memory: Option<usize>,
    canon: Option<&'a super::index::CanonMap>,
    live_base: usize,
    poll: &mut impl FnMut() -> Result<(), E>,
    admit: &mut impl FnMut(usize) -> bool,
    allow_data: bool,
    encoding: KeyEncoding,
) -> Result<Plan, E> {
    let mut poller = Poller { steps: 0, poll };
    // an inclusion in the top property alone needs no rewriting, since the run takes it
    // as an axiom that adds nothing (roadmap item 1282)
    let mut needed = false;
    let mut has_keys = false;
    let mut project = false;
    for &k in axioms {
        poller.tick()?;
        project |= projection_trigger(k);
        if let AxiomKind::HasKey(_, ops, ds) = k {
            let object_key = !ops.is_empty() && ds.is_empty();
            let data_key = allow_data && !ds.is_empty();
            if object_key || data_key {
                has_keys = true;
                needed = true;
                break;
            }
        }
        if !needed {
            needed = !super::index::top_inclusion(k) && ax_has_top_polled(k, &mut poller)?;
        }
    }
    let mut budget = PlanBudget {
        live_base,
        held: 0,
        admit,
    };
    if !needed {
        if project && canon.is_none() {
            return projection::plan(axioms, &mut budget, &mut poller);
        }
        return Ok(Plan::NotNeeded);
    }
    let mut data = allow_data.then_some(false);
    let mut inds: BTreeSet<&'a NamedIndividual> = BTreeSet::new();
    let mut bounds = KeyBounds::new();
    let mut key_props: BTreeSet<&'a DataProperty> = BTreeSet::new();
    let mut key_props_bytes = 0usize;
    let mut min_domain = 1;
    for (i, &k) in axioms.iter().enumerate() {
        poller.tick()?;
        // an inclusion in a top property is dropped below, and its subproperty, such as
        // a data property, keeps nothing from the rewriting
        if super::index::top_inclusion(k) {
            continue;
        }
        match blocked(
            k,
            &mut inds,
            &mut min_domain,
            canon,
            &mut data,
            &mut budget,
            &mut poller,
        )? {
            Blocked::Ok => {}
            Blocked::Ineligible => return Ok(Plan::NotNeeded),
            Blocked::BudgetDeclined => return Ok(Plan::Declined),
        }
        if has_keys && !index_key_bounds(k, i, &mut bounds, &mut budget, &mut poller)? {
            return Ok(Plan::Declined);
        }
        if has_keys && allow_data {
            let before = budget.held;
            if !collect_key_data_props(k, &mut key_props, &mut budget, &mut poller)? {
                return Ok(Plan::Declined);
            }
            key_props_bytes += budget.held - before;
        }
    }
    let mut has_disj = false;
    for &k in axioms {
        poller.tick()?;
        #[cfg(test)]
        let mut horn_ops = 0usize;
        #[cfg(test)]
        let mut horn_probed = false;
        let horn = dl::is_horn_polled(k, &mut || {
            #[cfg(test)]
            {
                if horn_ops == 16 {
                    super::admission_test::merge_phase_horn_check();
                    horn_probed = true;
                }
                horn_ops += 1;
            }
            poller.tick()
        })?;
        #[cfg(test)]
        if horn_probed {
            super::admission_test::merge_phase_horn_check_done();
        }
        if !horn {
            has_disj = true;
            break;
        }
    }
    if !has_disj {
        return Ok(Plan::NotNeeded);
    }
    // Data on a rewrite is useful only when there are named subjects or values.
    // A data-only unrooted run still uses its ordinary probe.
    if data == Some(true) && inds.is_empty() {
        return Ok(Plan::NotNeeded);
    }
    let (columns, columns_bytes) = if data == Some(true) && has_keys && !key_props.is_empty() {
        let sub_edges_before = budget.held;
        let Some(sub_edges) = build_key_sub_edges(axioms, &mut budget, &mut poller)? else {
            return Ok(Plan::Declined);
        };
        let sub_edges_bytes = budget.held - sub_edges_before;

        let targets_before = budget.held;
        let Some(targets) = build_key_targets(&key_props, &sub_edges, &mut budget, &mut poller)?
        else {
            return Ok(Plan::Declined);
        };
        let targets_bytes = budget.held - targets_before;
        drop(sub_edges);
        budget.release(sub_edges_bytes);

        let columns_base = budget.held;
        let Some(columns) = build_key_columns(
            &targets,
            &key_props,
            axioms,
            canon,
            &mut budget,
            &mut poller,
        )?
        else {
            return Ok(Plan::Declined);
        };
        let columns_bytes = budget.held - columns_base;
        drop(key_props);
        budget.release(key_props_bytes);
        drop(targets);
        budget.release(targets_bytes);
        (columns, columns_bytes)
    } else {
        drop(key_props);
        budget.release(key_props_bytes);
        (KeyColumns::new(), 0)
    };
    let inds_tree_bytes = btree_set_bytes::<&NamedIndividual>(inds.len());
    let Some(inds_vec_bytes) = inds
        .len()
        .checked_mul(std::mem::size_of::<&NamedIndividual>())
    else {
        return Ok(Plan::Declined);
    };
    if !budget.try_add(inds_vec_bytes) {
        return Ok(Plan::Declined);
    }
    let mut inds_vec: Vec<&'a NamedIndividual> = Vec::with_capacity(inds.len());
    #[cfg(test)]
    let mut drained_probed = false;
    for (drained, ind) in inds.into_iter().enumerate() {
        #[cfg(test)]
        if drained == 16 {
            super::admission_test::merge_phase_inds_drain();
            drained_probed = true;
        }
        #[cfg(not(test))]
        let _ = drained;
        poller.tick()?;
        inds_vec.push(ind);
    }
    #[cfg(test)]
    if drained_probed {
        super::admission_test::merge_phase_inds_drain_done();
    }
    let inds = inds_vec;
    budget.release(inds_tree_bytes);

    let n = inds.len();
    let limit = memory.map_or(KEY_AXIOMS, |m| (m / AXIOM_BYTES).min(KEY_AXIOMS));
    if !budget.try_add(axioms.len()) {
        return Ok(Plan::Declined);
    }
    // Item 1545 counts every key under both encodings and chooses before emitting. A
    // uniform choice needs only the totals, and only a mixed choice keeps a table.
    // The scan stops once the cheapest allowed count of the keys so far passes the limit,
    // so a known refusal does not collect the subjects of the later keys.
    let mut key_count = 0usize;
    let mut pair_total = 0usize;
    let mut factored_total = 0usize;
    let mut least = 0u128;
    let counted = key_costs_polled(
        axioms,
        &bounds,
        &columns,
        canon,
        &inds,
        limit,
        &mut budget,
        &mut poller,
        |cost| {
            key_count += 1;
            pair_total = pair_total.saturating_add(cost.pair.unwrap_or(usize::MAX));
            factored_total = factored_total.saturating_add(cost.factored.unwrap_or(usize::MAX));
            least += match encoding {
                #[cfg(test)]
                KeyEncoding::Pair => key_weight(cost.pair),
                KeyEncoding::Factored => key_weight(cost.factored),
                KeyEncoding::Auto => key_weight(cost.pair).min(key_weight(cost.factored)),
            };
            least <= limit as u128
        },
    )?;
    if !counted {
        return Ok(Plan::Declined);
    }
    let uniform = match encoding {
        #[cfg(test)]
        KeyEncoding::Pair => Some(false),
        KeyEncoding::Factored => Some(true),
        KeyEncoding::Auto => (pair_total <= limit).then_some(false),
    };
    let mut costs = Vec::new();
    let mut costs_bytes = 0;
    match uniform {
        Some(factored) => {
            let total = if factored { factored_total } else { pair_total };
            if total > limit {
                return Ok(Plan::Declined);
            }
        }
        None => {
            let Some((table, bytes)) = key_table_polled(
                axioms,
                &bounds,
                &columns,
                canon,
                &inds,
                limit,
                key_count,
                &mut budget,
                &mut poller,
            )?
            else {
                return Ok(Plan::Declined);
            };
            costs = table;
            costs_bytes = bytes;
            if !choose_key_encodings(
                &mut costs,
                axioms,
                encoding,
                limit,
                &mut budget,
                &mut poller,
            )? {
                return Ok(Plan::Declined);
            }
        }
    }
    let mut cx = Cx::default();
    let mut out = Reduction {
        axioms: Vec::new(),
        origin: Vec::new(),
        replaced: vec![false; axioms.len()],
        hub: None,
        data: data == Some(true),
        projection: false,
        key_bounds: BTreeMap::new(),
        axiom_heap_bytes: 0,
    };
    let mut any_replaced = false;
    let mut first_use = None;
    let mut keys = 0usize;
    let mut total = 0usize;
    for (i, &k) in axioms.iter().enumerate() {
        poller.tick()?;
        if let AxiomKind::HasKey(c, ops, ds) = k
            && (!ops.is_empty() || !ds.is_empty())
        {
            let mut subject_storage = Vec::new();
            let mut subject_bytes = 0;
            let mut subjects = inds.as_slice();
            // Items 1522 and 1545's factored encoding takes object keys only.
            let use_factored = ds.is_empty() && uniform.unwrap_or_else(|| costs[keys].use_factored);
            let selected =
                match select_key_bound(c, axioms, &bounds, canon, &mut budget, &mut poller)? {
                    Err(()) => return Ok(Plan::Declined),
                    Ok(selected) => selected,
                };
            if let Some(SelectedBound {
                bound,
                subjects: names,
                bytes,
            }) = selected
            {
                subject_storage = names;
                subject_bytes = bytes;
                if subject_storage.len() < n {
                    subjects = &subject_storage;
                    if let Some(origin) = bound.origin {
                        let len = out.key_bounds.len();
                        let old = btree_map_bytes::<usize, usize>(len);
                        let new = btree_map_bytes::<usize, usize>(len + 1);
                        if !budget.try_add(new.saturating_sub(old)) {
                            return Ok(Plan::Declined);
                        }
                        out.key_bounds.insert(i, origin);
                    }
                }
            }
            let (data_key, pairs_bytes, count) = if use_factored {
                let mut cost = KeyCost::object(i, subjects.len(), n, ops.len());
                cost.use_factored = true;
                debug_assert!(uniform.is_some() || costs[keys] == cost);
                (None, 0, cost.chosen())
            } else {
                let pair_base = budget.held;
                let Some(data_key) = KeyExpansion::plan(
                    ds,
                    &columns,
                    subjects,
                    ops.is_empty(),
                    limit,
                    &mut budget,
                    &mut poller,
                )?
                else {
                    return Ok(Plan::Declined);
                };
                let pairs_bytes = budget.held - pair_base;
                let count = key_axiom_count(subjects.len(), n, ops.len(), &data_key);
                debug_assert!(
                    uniform.is_some()
                        || (!costs[keys].use_factored && costs[keys].chosen() == count)
                );
                (Some(data_key), pairs_bytes, count)
            };
            let Some(count) = count else {
                return Ok(Plan::Declined);
            };
            let Some(next) = total.checked_add(count).filter(|&n| n <= limit) else {
                return Ok(Plan::Declined);
            };
            total = next;
            let Ok(c_rewritten_heap) = estimate_ce_polled(c, &mut poller)? else {
                return Ok(Plan::NotNeeded);
            };
            let mut ops_has_top = false;
            for p in ops {
                poller.tick()?;
                if is_top(p) {
                    ops_has_top = true;
                }
            }
            let before = cx.used;
            // a class expression other than a name is named once, so that the many
            // axioms of the key hold a name and not a copy of the expression; when the
            // rewrite itself produces a named class (e.g., `≥0 topObjectProperty` ->
            // `owl:Thing`), reuse that name directly without emitting a fresh equivalence
            let (owned_name, owned_name_len) = match c {
                ClassExpression::Class(_) => {
                    if ops_has_top {
                        cx.used = true;
                    }
                    if cx.used && !before {
                        first_use.get_or_insert(i);
                    }
                    (None, 0)
                }
                ClassExpression::ObjectMinCardinality(0, p, _) if is_top(p) => {
                    if ops_has_top {
                        cx.used = true;
                    }
                    if cx.used && !before {
                        first_use.get_or_insert(i);
                    }
                    if inds.len() < 2 {
                        (None, 0)
                    } else {
                        let thing_len = vocab::OWL_THING.len();
                        if !budget.try_add(thing_len) {
                            return Ok(Plan::Declined);
                        }
                        (Some(ClassExpression::Class(Class::thing())), thing_len)
                    }
                }
                _ => {
                    if !budget.try_add(c_rewritten_heap) {
                        return Ok(Plan::Declined);
                    }
                    let rewritten_c = cx.ce_polled(c, &mut poller)?.expect("pre-validated");
                    if ops_has_top {
                        cx.used = true;
                    }
                    if cx.used && !before {
                        first_use.get_or_insert(i);
                    }
                    if matches!(rewritten_c, ClassExpression::Class(_)) {
                        (Some(rewritten_c), c_rewritten_heap)
                    } else {
                        let name_len = PREFIX.len() + 1 + dec_len(keys);
                        if !budget.try_add(name_len) {
                            return Ok(Plan::Declined);
                        }
                        let name = ClassExpression::Class(exact_k_class(keys, name_len));
                        let eq_heap = btree_set_bytes::<ClassExpression>(2)
                            .saturating_add(name_len)
                            .saturating_add(c_rewritten_heap);
                        if !push_axiom_polled(
                            &mut out,
                            &mut budget,
                            i,
                            eq_heap,
                            c_rewritten_heap,
                            || {
                                Ok(AxiomKind::EquivalentClasses(btree_set_2(
                                    name.clone(),
                                    rewritten_c,
                                )))
                            },
                        )? {
                            return Ok(Plan::Declined);
                        }
                        (Some(name), name_len)
                    }
                }
            };
            let key_c = owned_name.as_ref().unwrap_or(c);
            let ok = if use_factored {
                factored_key_budgeted(
                    keys,
                    key_c,
                    ops,
                    &inds,
                    subjects,
                    i,
                    &mut out,
                    &mut budget,
                    &mut poller,
                )?
            } else {
                pair_key_budgeted(
                    keys,
                    key_c,
                    ops,
                    data_key.as_ref().expect("pair key planned"),
                    &inds,
                    subjects,
                    i,
                    &mut out,
                    &mut budget,
                    &mut poller,
                )?
            };
            drop(data_key);
            budget.release(pairs_bytes);
            drop(owned_name);
            budget.release(owned_name_len);
            drop(subject_storage);
            budget.release(subject_bytes);
            if !ok {
                return Ok(Plan::Declined);
            }
            keys += 1;
            out.replaced[i] = true;
            any_replaced = true;
            continue;
        }
        if !ax_has_top_polled(k, &mut poller)? {
            continue;
        }
        if !retarget_eligible_polled(k, &mut poller)? {
            return Ok(Plan::NotNeeded);
        }
        let before = cx.used;
        if !retarget_into(
            &mut cx,
            k,
            min_domain,
            i,
            &mut out,
            &mut budget,
            &mut poller,
        )? {
            return Ok(Plan::Declined);
        }
        if cx.used && !before {
            first_use.get_or_insert(i);
        }
        out.replaced[i] = true;
        any_replaced = true;
    }
    drop(columns);
    budget.release(columns_bytes);
    drop(costs);
    budget.release(costs_bytes);
    drop(inds);
    budget.release(inds_vec_bytes);
    let bounds_bytes = btree_map_bytes::<(u64, usize), KeyBound<'_>>(bounds.len());
    drop(bounds);
    budget.release(bounds_bytes);

    if let Some(i) = first_use {
        let hub_len = HUB_IRI.len();
        if !budget.try_add(hub_len) {
            return Ok(Plan::Declined);
        }
        out.hub = Some(NamedIndividual::new(HUB_IRI));
        let u_len = U_IRI.len();
        let reach_heap = vocab::OWL_THING
            .len()
            .saturating_add(u_len)
            .saturating_add(std::mem::size_of::<ClassExpression>())
            .saturating_add(btree_set_bytes::<Individual>(1))
            .saturating_add(hub_len);
        if !push_axiom_polled(&mut out, &mut budget, i, reach_heap, 0, || {
            Ok(AxiomKind::SubClassOf(
                ClassExpression::Class(Class::thing()),
                ClassExpression::ObjectSomeValuesFrom(
                    ObjectPropertyExpression::Property(u()),
                    Box::new(ClassExpression::ObjectOneOf(btree_set_1(hub()))),
                ),
            ))
        })? {
            return Ok(Plan::Declined);
        }
        if !push_axiom_polled(&mut out, &mut budget, i, u_len, 0, || {
            Ok(AxiomKind::SymmetricObjectProperty(
                ObjectPropertyExpression::Property(u()),
            ))
        })? {
            return Ok(Plan::Declined);
        }
        if !push_axiom_polled(&mut out, &mut budget, i, u_len, 0, || {
            Ok(AxiomKind::TransitiveObjectProperty(
                ObjectPropertyExpression::Property(u()),
            ))
        })? {
            return Ok(Plan::Declined);
        }
    }
    // the classes and individuals of the replaced axioms stay in the signature, though the
    // rewriting may drop them
    let mut sig_at: BTreeMap<SigRef<'a>, usize> = BTreeMap::new();
    for (i, &k) in axioms.iter().enumerate() {
        poller.tick()?;
        if out.replaced[i] {
            let res = visit_axiom_entities(k, &mut |e| {
                poller.tick().map_err(VisitStop::Poll)?;
                let key = match e {
                    EntityRef::Class(c) => SigRef::Class(c),
                    EntityRef::NamedIndividual(n) => SigRef::NamedIndividual(n),
                    _ => return Ok(()),
                };
                if !sig_at.contains_key(&key) {
                    let old_tree = btree_map_bytes::<SigRef<'_>, usize>(sig_at.len());
                    let new_tree = btree_map_bytes::<SigRef<'_>, usize>(sig_at.len() + 1);
                    let add = new_tree.saturating_sub(old_tree);
                    if !budget.try_add(add) {
                        return Err(VisitStop::BudgetDeclined);
                    }
                    sig_at.insert(key, i);
                }
                Ok(())
            });
            match res {
                Ok(()) => {}
                Err(VisitStop::BudgetDeclined) => return Ok(Plan::Declined),
                Err(VisitStop::Poll(e)) => return Err(e),
                Err(VisitStop::Ineligible) => unreachable!(),
            }
        }
    }
    let sig_tree_bytes = btree_map_bytes::<SigRef<'_>, usize>(sig_at.len());
    for (key, origin_i) in sig_at {
        poller.tick()?;
        let ok = match key {
            SigRef::Class(c) => {
                let h = c.as_str().len();
                push_axiom_polled(&mut out, &mut budget, origin_i, h, 0, || {
                    Ok(AxiomKind::Declaration(Entity::Class(Class::new(
                        c.as_str().to_owned(),
                    ))))
                })?
            }
            SigRef::NamedIndividual(n) => {
                let h = vocab::OWL_THING.len().saturating_add(n.as_str().len());
                push_axiom_polled(&mut out, &mut budget, origin_i, h, 0, || {
                    Ok(AxiomKind::ClassAssertion(
                        ClassExpression::Class(Class::thing()),
                        Individual::Named(super::index::exact_individual(n)),
                    ))
                })?
            }
        };
        if !ok {
            return Ok(Plan::Declined);
        }
    }
    budget.release(sig_tree_bytes);
    if any_replaced {
        Ok(Plan::Ready(out))
    } else {
        Ok(Plan::NotNeeded)
    }
}

fn key_nominal(individual: &NamedIndividual) -> ClassExpression {
    ClassExpression::ObjectOneOf(btree_set_1(Individual::Named(
        super::index::exact_individual(individual),
    )))
}

fn key_property(property: &ObjectPropertyExpression) -> ObjectPropertyExpression {
    if !is_top(property) {
        return property.clone();
    }
    match property {
        ObjectPropertyExpression::Property(_) => ObjectPropertyExpression::Property(u()),
        ObjectPropertyExpression::InverseOf(_) => ObjectPropertyExpression::InverseOf(u()),
    }
}

/// Emits the factored class axioms that stand for the key `HasKey(c (ops) ())`, number `k`,
/// with markers over the named individuals `inds` and value marks and identifying
/// inclusions over `subjects`, admitting every axiom and temporary buffer against `budget`
/// and polling `poller` cooperatively on every emitted axiom and every key role inside the
/// final key-body construction. Returns `Ok(false)` when `budget` declines.
#[allow(clippy::too_many_arguments)]
fn factored_key_budgeted<E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    k: usize,
    c: &ClassExpression,
    ops: &BTreeSet<ObjectPropertyExpression>,
    inds: &[&NamedIndividual],
    subjects: &[&NamedIndividual],
    origin_i: usize,
    out: &mut Reduction,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    use ClassExpression as C;
    // With at most one subject, two named instances of `C` already denote one element.
    if subjects.len() < 2 {
        return Ok(true);
    }
    let one_node = btree_set_bytes::<Individual>(1);
    let inter2_node = btree_set_bytes::<ClassExpression>(2);
    let box_ce = std::mem::size_of::<ClassExpression>();
    let c_heap = ce_retained_bytes(c);
    let n_len = PREFIX.len() + 1 + dec_len(k);
    let named = || C::Class(exact_n_class(k, n_len));
    let v_prefix = n_len + 1;
    let v_len = |j: usize, b: usize| v_prefix + dec_len(j) + 1 + dec_len(b);
    let v = |j: usize, b: usize| C::Class(exact_v_class(k, j, b, v_len(j, b)));

    for &i in inds {
        poller.tick()?;
        let heap = one_node
            .saturating_add(i.as_str().len())
            .saturating_add(n_len);
        if !push_axiom_polled(out, budget, origin_i, heap, 0, || {
            Ok(AxiomKind::SubClassOf(key_nominal(i), named()))
        })? {
            return Ok(false);
        }
    }

    // The markers range over all original names, and the value marks and identifying
    // inclusions over the subjects that the bound leaves.
    let body_node = btree_set_bytes::<ClassExpression>(2usize.saturating_add(ops.len()));
    for (b, &ib) in subjects.iter().enumerate() {
        let ib_len = ib.as_str().len();
        let mut body_heap = body_node
            .saturating_add(n_len)
            .saturating_add(c_heap)
            .saturating_add(one_node)
            .saturating_add(ib_len);
        for (j, r) in ops.iter().enumerate() {
            poller.tick()?;
            let restriction_heap = ope_rewritten_bytes(r)
                .saturating_add(box_ce)
                .saturating_add(v_len(j, b));
            let ax_heap = inter2_node
                .saturating_add(one_node)
                .saturating_add(ib_len)
                .saturating_add(c_heap)
                .saturating_add(restriction_heap);
            if !push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                Ok(AxiomKind::SubClassOf(
                    C::ObjectIntersectionOf(btree_set_2(key_nominal(ib), c.clone())),
                    C::ObjectAllValuesFrom(key_property(r), Box::new(v(j, b))),
                ))
            })? {
                return Ok(false);
            }
            body_heap = body_heap
                .saturating_add(restriction_heap)
                .saturating_add(inter2_node)
                .saturating_add(n_len);
        }
        poller.tick()?;
        if !push_axiom_polled(out, budget, origin_i, body_heap, 0, || {
            let mut body = btree_set_2(named(), c.clone());
            #[cfg(test)]
            let mut probed = false;
            for (j, r) in ops.iter().enumerate() {
                #[cfg(test)]
                if j == 1 {
                    super::admission_test::merge_phase_key_body();
                    probed = true;
                }
                poller.tick()?;
                body.insert(C::ObjectSomeValuesFrom(
                    key_property(r),
                    Box::new(C::ObjectIntersectionOf(btree_set_2(named(), v(j, b)))),
                ));
            }
            #[cfg(test)]
            if probed {
                super::admission_test::merge_phase_key_body_done();
            }
            Ok(AxiomKind::SubClassOf(
                C::ObjectIntersectionOf(body),
                key_nominal(ib),
            ))
        })? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Marks the shared named values and the shared singleton data values of each subject
/// pair, for object, data and mixed keys, and joins its marks to derive equality. Admit
/// allocations and poll in each value loop and final key body.
#[allow(clippy::too_many_arguments)]
fn pair_key_budgeted<E, F: FnMut(usize) -> bool, P: FnMut() -> Result<(), E>>(
    k: usize,
    c: &ClassExpression,
    ops: &BTreeSet<ObjectPropertyExpression>,
    data: &KeyExpansion<'_, '_>,
    inds: &[&NamedIndividual],
    subjects: &[&NamedIndividual],
    origin_i: usize,
    out: &mut Reduction,
    budget: &mut PlanBudget<'_, F>,
    poller: &mut Poller<'_, E, P>,
) -> Result<bool, E> {
    use ClassExpression as C;
    if subjects.len() < 2 || data.pairs.as_ref().is_some_and(BTreeSet::is_empty) {
        return Ok(true);
    }
    let one_node = btree_set_bytes::<Individual>(1);
    let inter2_node = btree_set_bytes::<ClassExpression>(2);
    let box_ce = std::mem::size_of::<ClassExpression>();
    let c_heap = ce_retained_bytes(c);
    let v_prefix = PREFIX.len() + 1 + dec_len(k) + 1;
    let m_prefix = PREFIX.len() + 1 + dec_len(k) + 1;
    // V_jb holds the r_j-values of b when b is a C
    let v_len = |j: usize, b: usize| v_prefix + dec_len(j) + 1 + dec_len(b);
    let m_len =
        |j: usize, a: usize, b: usize| m_prefix + dec_len(j) + 1 + dec_len(a) + 1 + dec_len(b);
    let v = |j: usize, b: usize| exact_v_class(k, j, b, v_len(j, b));
    let m_cls = |j: usize, a: usize, b: usize| exact_m_class(k, j, a, b, m_len(j, a, b));
    for (b, &ib) in subjects.iter().enumerate().skip(1) {
        let ib_len = ib.as_str().len();
        for (j, r) in ops.iter().enumerate() {
            poller.tick()?;
            let ax_heap = inter2_node
                .saturating_add(one_node)
                .saturating_add(ib_len)
                .saturating_add(c_heap)
                .saturating_add(ope_rewritten_bytes(r))
                .saturating_add(box_ce)
                .saturating_add(v_len(j, b));
            if !push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                Ok(AxiomKind::SubClassOf(
                    C::ObjectIntersectionOf(btree_set_2(key_nominal(ib), c.clone())),
                    C::ObjectAllValuesFrom(key_property(r), Box::new(C::Class(v(j, b)))),
                ))
            })? {
                return Ok(false);
            }
        }
    }
    let body_node = btree_set_bytes::<ClassExpression>(
        2usize
            .saturating_add(ops.len())
            .saturating_add(data.properties.len()),
    );
    let mut selected = data.pairs.iter().flatten().copied();
    let mut all = (0..subjects.len()).flat_map(|a| ((a + 1)..subjects.len()).map(move |b| (a, b)));
    let pairs = std::iter::from_fn(|| {
        if data.pairs.is_some() {
            selected.next()
        } else {
            all.next()
        }
    });
    let mut data_reads = 0usize;
    for (a, b) in pairs {
        let (ia, ib) = (subjects[a], subjects[b]);
        let ia_len = ia.as_str().len();
        let ib_len = ib.as_str().len();
        let mut m_total_len = 0usize;
        for (j, r) in ops.iter().enumerate() {
            let r_len = ope_rewritten_bytes(r);
            let vj_len = v_len(j, b);
            let mj_len = m_len(j, a, b);
            m_total_len = m_total_len.saturating_add(mj_len);
            let tmp_len = mj_len.saturating_add(vj_len);
            if !budget.try_add(tmp_len) {
                return Ok(false);
            }
            // M_jab: a has a named r_j-value that b, a C, has too
            let m = m_cls(j, a, b);
            let vj = v(j, b);
            for &ic in inds {
                poller.tick()?;
                let ax_heap = inter2_node
                    .saturating_add(one_node)
                    .saturating_add(ia_len)
                    .saturating_add(r_len)
                    .saturating_add(box_ce)
                    .saturating_add(inter2_node)
                    .saturating_add(one_node)
                    .saturating_add(ic.as_str().len())
                    .saturating_add(vj_len)
                    .saturating_add(mj_len);
                if !push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                    Ok(AxiomKind::SubClassOf(
                        C::ObjectIntersectionOf(btree_set_2(
                            key_nominal(ia),
                            C::ObjectSomeValuesFrom(
                                key_property(r),
                                Box::new(C::ObjectIntersectionOf(btree_set_2(
                                    key_nominal(ic),
                                    C::Class(vj.clone()),
                                ))),
                            ),
                        )),
                        C::Class(m.clone()),
                    ))
                })? {
                    return Ok(false);
                }
            }
            drop((m, vj));
            budget.release(tmp_len);
        }
        if !data.properties.is_empty() {
            poller.tick()?;
            let link = || ObjectPropertyExpression::Property(ObjectProperty::new(KEY_LINK_IRI));
            let link_heap = KEY_LINK_IRI
                .len()
                .saturating_add(ia_len)
                .saturating_add(ib_len);
            let named = |i| Individual::Named(super::index::exact_individual(i));
            if !push_axiom_polled(out, budget, origin_i, link_heap, 0, || {
                Ok(AxiomKind::ObjectPropertyAssertion(
                    link(),
                    named(ia),
                    named(ib),
                ))
            })? {
                return Ok(false);
            }
            let and3 = |a, b, c| {
                let mut items = btree_set_2(a, b);
                items.insert(c);
                C::ObjectIntersectionOf(items)
            };
            let inter3 = btree_set_bytes::<ClassExpression>(3);
            for (column, d) in data.properties.iter().enumerate() {
                poller.tick()?;
                let j = ops.len() + column;
                let mark_len = m_len(j, a, b);
                m_total_len = m_total_len.saturating_add(mark_len);
                for value in data.columns.get(d).values() {
                    poller.tick()?;
                    data_reads += 1;
                    if data_reads > KEY_AXIOMS {
                        return Ok(false);
                    }
                    if !value.matches(ia, ib, data.pairs.is_none()) {
                        continue;
                    }
                    let v = value.literal;
                    let value_heap = d.as_str().len().saturating_add(lit_retained_bytes(v));
                    let ax_heap = inter3
                        .saturating_mul(2)
                        .saturating_add(one_node.saturating_mul(2))
                        .saturating_add(ia_len)
                        .saturating_add(ib_len)
                        .saturating_add(c_heap)
                        .saturating_add(value_heap.saturating_mul(2))
                        .saturating_add(box_ce)
                        .saturating_add(KEY_LINK_IRI.len())
                        .saturating_add(mark_len);
                    if !push_axiom_polled(out, budget, origin_i, ax_heap, 0, || {
                        let has_value = || C::DataHasValue(d.clone(), v.clone());
                        let filler = and3(key_nominal(ib), c.clone(), has_value());
                        Ok(AxiomKind::SubClassOf(
                            and3(
                                key_nominal(ia),
                                has_value(),
                                C::ObjectSomeValuesFrom(link(), Box::new(filler)),
                            ),
                            C::Class(m_cls(j, a, b)),
                        ))
                    })? {
                        return Ok(false);
                    }
                }
            }
        }
        poller.tick()?;
        let final_heap = body_node
            .saturating_add(one_node)
            .saturating_add(ia_len)
            .saturating_add(c_heap)
            .saturating_add(m_total_len)
            .saturating_add(one_node)
            .saturating_add(ib.as_str().len());
        if !push_axiom_polled(out, budget, origin_i, final_heap, 0, || {
            let mut body = BTreeSet::new();
            body.insert(key_nominal(ia));
            body.insert(c.clone());
            #[cfg(test)]
            let mut probed = false;
            for j in 0..ops.len().saturating_add(data.properties.len()) {
                #[cfg(test)]
                if j == 1 {
                    super::admission_test::merge_phase_key_body();
                    probed = true;
                }
                poller.tick()?;
                body.insert(C::Class(m_cls(j, a, b)));
            }
            #[cfg(test)]
            if probed {
                super::admission_test::merge_phase_key_body_done();
            }
            Ok(AxiomKind::SubClassOf(
                C::ObjectIntersectionOf(body),
                key_nominal(ib),
            ))
        })? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_input(class: &str, bound: &str) -> Vec<Axiom> {
        crate::ofn_read::parse(&format!(
            "Prefix(:=<urn:test:>)
             Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
             Ontology(
               HasKey({class} (:r :s) ())
               {bound}
               SubClassOf(:Q ObjectUnionOf(:A :B))
               Declaration(NamedIndividual(:a))
               Declaration(NamedIndividual(:b))
               Declaration(NamedIndividual(:v0))
               Declaration(NamedIndividual(:v1))
             )",
        ))
        .unwrap()
        .axioms
    }

    fn key_rules(red: &Reduction) -> usize {
        red.axioms
            .iter()
            .zip(&red.origin)
            .filter(|(a, origin)| **origin == 0 && matches!(a, AxiomKind::SubClassOf(..)))
            .count()
    }

    #[test]
    fn key_reduction_bounds_the_subjects_by_one_positive_named_enumeration() {
        let cases = [
            (":K", "EquivalentClasses(:K ObjectOneOf(:a :b))", 11),
            (
                ":K",
                "SubClassOf(:K ObjectIntersectionOf(:Gate ObjectOneOf(:a :b)))",
                11,
            ),
            (
                ":K",
                "SubClassOf(:K ObjectOneOf(:a :b)) SubClassOf(:K ObjectOneOf(:v0 :v1))",
                11,
            ),
            (
                "ObjectUnionOf(:K :U)",
                "SubClassOf(ObjectUnionOf(:K :U) ObjectOneOf(:a :b))",
                11,
            ),
            ("owl:Thing", "SubClassOf(owl:Thing ObjectOneOf(:a :b))", 11),
            (":K", "SubClassOf(ObjectOneOf(:a :b) :K)", 60),
            (
                ":K",
                "SubClassOf(ObjectIntersectionOf(:K :Gate) ObjectOneOf(:a :b))",
                60,
            ),
            (
                ":K",
                "SubClassOf(:K ObjectUnionOf(:Gate ObjectOneOf(:a :b)))",
                60,
            ),
            (":K", "SubClassOf(:K ObjectOneOf(:a :b _:blank))", 60),
        ];
        for (class, bound, expected) in cases {
            let input = key_input(class, bound);
            let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
            let red = plan(&axioms, None, None).unwrap();
            assert_eq!(key_rules(&red), expected, "{bound}");
            assert!(!red.replaced[1], "the bound is retained: {bound}");
        }
    }

    #[test]
    fn a_key_subject_bound_keeps_its_origin_and_checks_its_report() {
        let input = key_input(
            ":K",
            "SubClassOf(:K ObjectIntersectionOf(ObjectOneOf(:a :b)
                   ObjectHasValue(owl:topObjectProperty :a)))",
        );
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let red = plan(&axioms, None, None).unwrap();
        assert_eq!(red.key_bounds.get(&0), Some(&1));
        assert_eq!(key_rules(&red), 11);
        let rewritten = red
            .axioms
            .iter()
            .zip(&red.origin)
            .find(|(a, i)| **i == 1 && matches!(a, AxiomKind::SubClassOf(..)))
            .unwrap()
            .0;
        let mut excluded = vec![Excluded {
            axiom: rewritten.clone(),
            gap: Gap::Partial("test bound gap"),
        }];
        assert!(
            red.restore(&axioms, &mut excluded, &mut |_| Ok(()))
                .unwrap()
        );
        assert_eq!(excluded.len(), 2);
        for original in &axioms[..2] {
            assert!(
                excluded
                    .iter()
                    .any(|e| e.axiom == **original && matches!(e.gap, Gap::Partial(_)))
            );
        }

        let input = key_input(":K", "SubClassOf(:K ObjectOneOf(:a :b))");
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let red = plan(&axioms, None, None).unwrap();
        let mut excluded = vec![Excluded {
            axiom: axioms[1].clone(),
            gap: Gap::Partial("test unreplaced bound gap"),
        }];
        assert!(
            red.restore(&axioms, &mut excluded, &mut |_| Ok(()))
                .unwrap()
        );
        assert!(
            excluded
                .iter()
                .any(|e| e.axiom == *axioms[0] && matches!(e.gap, Gap::Partial(_)))
        );
    }

    #[test]
    fn a_bound_with_one_canonical_subject_needs_no_key_rule() {
        let input = key_input(":K", "SubClassOf(:K ObjectOneOf(:a :b))");
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let [a, b] = ["urn:test:a", "urn:test:b"].map(NamedIndividual::new);
        let canon = super::super::index::CanonMap::new_from_parts(
            vec![a.clone()],
            [(a, 0), (b, 0)].into_iter().collect(),
            None,
            0,
            0,
        );
        let red = plan(&axioms, None, Some(&canon)).unwrap();
        assert_eq!(key_rules(&red), 0);
        assert!(red.replaced[0] && !red.replaced[1]);
        assert_eq!(red.key_bounds.get(&0), Some(&1));
    }

    #[test]
    fn collecting_wide_key_subjects_admits_and_polls_the_deduplication() {
        let inds = (0..3 * POLL_WORK)
            .map(|i| Individual::named(format!("urn:test:i{i}")))
            .collect();
        let mut poller = Poller {
            steps: 0,
            poll: &mut || Ok::<_, ()>(()),
        };
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |n| n == 0,
        };
        assert!(
            key_subjects(&inds, None, &mut budget, &mut poller)
                .unwrap()
                .is_none()
        );
        assert_eq!(budget.held, 0);

        let mut calls = 0;
        let mut poll = || {
            calls += 1;
            if calls == 2 { Err(()) } else { Ok(()) }
        };
        let mut poller = Poller {
            steps: 0,
            poll: &mut poll,
        };
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |_| true,
        };
        assert!(key_subjects(&inds, None, &mut budget, &mut poller).is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn a_universal_has_value_keeps_its_individual_without_asking_for_the_hub() {
        let input = crate::ofn_read::parse(
            "Prefix(:=<urn:test:>)
             Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
             Ontology(
               SubClassOf(:A ObjectHasValue(ObjectInverseOf(owl:topObjectProperty) :only))
               SubClassOf(:A ObjectUnionOf(:B :C))
               SubClassOf(:X ObjectSomeValuesFrom(owl:topObjectProperty :A))
             )",
        )
        .unwrap();
        let axioms: Vec<_> = input.axioms.iter().map(|axiom| &axiom.kind).collect();
        let red = plan(&axioms[..2], None, None).unwrap();
        assert_eq!(red.replaced, [true, false]);
        assert!(red.hub.is_none());
        let thing = ClassExpression::Class(Class::thing());
        let a = ClassExpression::Class(Class::new("urn:test:A"));
        assert!(
            red.axioms
                .contains(&AxiomKind::SubClassOf(a, thing.clone()))
        );
        assert!(red.axioms.contains(&AxiomKind::ClassAssertion(
            thing,
            Individual::named("urn:test:only"),
        )));

        let red = plan(&axioms, None, None).unwrap();
        assert!(red.hub.is_some());
        let symmetry = AxiomKind::SymmetricObjectProperty(ObjectPropertyExpression::Property(u()));
        let pos = red.axioms.iter().position(|a| *a == symmetry).unwrap();
        assert_eq!(red.origin[pos], 2, "the genuine universal use owns the hub");
    }

    fn factored_plan(axioms: &[&AxiomKind], memory: Option<usize>) -> Plan {
        plan_with_keys(
            axioms,
            memory,
            None,
            0,
            &mut || Ok::<(), ()>(()),
            &mut |_| true,
            KeyEncoding::Factored,
        )
        .unwrap()
    }

    fn wide_object_key() -> Vec<Axiom> {
        use std::fmt::Write;
        let mut input = String::from(
            "Prefix(:=<urn:test:>) Ontology(
             SubClassOf(:Z ObjectUnionOf(:X :Y))
             ClassAssertion(:K :a)
             ClassAssertion(:K :b)
             HasKey(:K (",
        );
        let suffix = "r".repeat(512);
        for i in 0..160 {
            write!(input, " :role{i:03}_{suffix}").unwrap();
        }
        input.push_str(") ()))");
        crate::ofn_read::parse(&input).unwrap().axioms
    }

    #[test]
    fn factored_key_admits_wide_body_before_allocating() {
        use super::super::numeric::tests::measure;

        let input = wide_object_key();
        let axioms: Vec<_> = input.iter().map(|ax| &ax.kind).collect();
        let mut admitted_peak = 0;
        let (plan, sample) = measure(|| {
            plan_with_keys(
                &axioms,
                None,
                None,
                0,
                &mut || Ok::<(), Error>(()),
                &mut |bytes| {
                    admitted_peak = admitted_peak.max(bytes);
                    true
                },
                KeyEncoding::Factored,
            )
            .unwrap()
        });
        let Plan::Ready(red) = plan else {
            panic!("the wide factored key must be admitted");
        };
        assert!(sample.live > 128 * 1024, "expected a wide retained body");
        assert!(
            admitted_peak >= sample.peak,
            "admitted peak {admitted_peak} is below measured peak {}",
            sample.peak
        );
        assert!(
            red.retained_bytes() >= sample.live,
            "retained estimate {} is below measured live bytes {}",
            red.retained_bytes(),
            sample.live
        );
        drop(red);

        let cap = sample.live / 2;
        let (plan, refused) = measure(|| {
            plan_with_keys(
                &axioms,
                None,
                None,
                0,
                &mut || Ok::<(), Error>(()),
                &mut |bytes| bytes <= cap,
                KeyEncoding::Factored,
            )
            .unwrap()
        });
        assert!(matches!(plan, Plan::Declined));
        assert!(refused.peak <= cap, "refusal allocated past the cap");
        assert_eq!(refused.live, 0, "refusal retained a partial reduction");
    }

    #[test]
    fn factored_key_polls_inside_wide_body() {
        use super::super::admission_test::{MergePhase, with_merge_probe};
        use std::{cell::Cell, rc::Rc};

        let input = wide_object_key();
        let axioms: Vec<_> = input.iter().map(|ax| &ax.kind).collect();
        let entered = Rc::new(Cell::new(false));
        let finished = Rc::new(Cell::new(false));
        let entered_at_probe = Rc::clone(&entered);
        let finished_at_probe = Rc::clone(&finished);
        let result = with_merge_probe(
            move |phase| match phase {
                MergePhase::PlanKeyBody { .. } => entered_at_probe.set(true),
                MergePhase::PlanKeyBodyDone { .. } => finished_at_probe.set(true),
                _ => {}
            },
            || {
                plan_with_keys(
                    &axioms,
                    None,
                    None,
                    0,
                    &mut || {
                        if entered.get() {
                            Err(Error::Cancelled)
                        } else {
                            Ok(())
                        }
                    },
                    &mut |_| true,
                    KeyEncoding::Factored,
                )
            },
        );
        assert!(entered.get(), "the factored body must start");
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(!finished.get(), "cancellation must stop inside the body");
    }

    fn encoded_plan(axioms: &[&AxiomKind], memory: Option<usize>, encoding: KeyEncoding) -> Plan {
        plan_with_keys(
            axioms,
            memory,
            None,
            0,
            &mut || Ok::<(), ()>(()),
            &mut |_| true,
            encoding,
        )
        .unwrap()
    }

    /// Whether the reduction made the fresh class of a key's factored encoding.
    fn factored_key(red: &Reduction, k: usize) -> bool {
        let named = ClassExpression::Class(Class::new(format!("{PREFIX}n{k}")));
        red.axioms
            .iter()
            .any(|ax| matches!(ax, AxiomKind::SubClassOf(_, rhs) if *rhs == named))
    }

    /// Whether the reduction made a pair mark of a key's pair encoding.
    fn paired_key(red: &Reduction, k: usize) -> bool {
        let prefix = format!("{PREFIX}m{k}-");
        red.axioms.iter().any(|ax| {
            matches!(ax, AxiomKind::SubClassOf(_, ClassExpression::Class(c))
                if c.as_str().starts_with(&prefix))
        })
    }

    #[test]
    fn a_factored_key_takes_the_subject_bound_and_keeps_every_named_value() {
        // four names, two bounded subjects and two properties make n + s(m + 1) = 10
        for (bound, expected, bounded) in [
            ("SubClassOf(:K ObjectOneOf(:a :b))", 10, true),
            ("EquivalentClasses(:K ObjectOneOf(:a :b))", 10, true),
            ("SubClassOf(ObjectOneOf(:a :b) :K)", 16, false),
        ] {
            let input = key_input(":K", bound);
            let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
            let Plan::Ready(red) = encoded_plan(&axioms, None, KeyEncoding::Factored) else {
                panic!("the factored key must be admitted: {bound}");
            };
            assert_eq!(key_rules(&red), expected, "{bound}");
            assert_eq!(red.key_bounds.get(&0) == Some(&1), bounded, "{bound}");
            assert!(!red.replaced[1], "the bound is retained: {bound}");
            let markers = red
                .axioms
                .iter()
                .filter(|ax| {
                    matches!(ax, AxiomKind::SubClassOf(_, ClassExpression::Class(c))
                        if c.as_str() == format!("{PREFIX}n0"))
                })
                .count();
            assert_eq!(markers, 4, "every original name stays a value: {bound}");
            let identified: BTreeSet<_> = red
                .axioms
                .iter()
                .filter_map(|ax| match ax {
                    AxiomKind::SubClassOf(
                        ClassExpression::ObjectIntersectionOf(_),
                        rhs @ ClassExpression::ObjectOneOf(_),
                    ) => Some(rhs.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(identified.len(), if bounded { 2 } else { 4 }, "{bound}");

            // the plan admits exactly the inclusions that the factored key emits
            let exact = Some(expected * AXIOM_BYTES);
            let short = Some((expected - 1) * AXIOM_BYTES);
            assert!(matches!(
                encoded_plan(&axioms, exact, KeyEncoding::Factored),
                Plan::Ready(_)
            ));
            assert!(matches!(
                encoded_plan(&axioms, short, KeyEncoding::Factored),
                Plan::Declined
            ));
        }
    }

    #[test]
    fn a_factored_key_bound_checks_its_report() {
        let input = key_input(":K", "SubClassOf(:K ObjectOneOf(:a :b))");
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let Plan::Ready(red) = encoded_plan(&axioms, None, KeyEncoding::Factored) else {
            panic!("the factored key must be admitted");
        };
        let mut excluded = vec![Excluded {
            axiom: axioms[1].clone(),
            gap: Gap::Partial("test unreplaced bound gap"),
        }];
        assert!(
            red.restore(&axioms, &mut excluded, &mut |_| Ok(()))
                .unwrap()
        );
        assert!(
            excluded
                .iter()
                .any(|e| e.axiom == *axioms[0] && matches!(e.gap, Gap::Partial(_))),
            "{excluded:?}"
        );
    }

    #[test]
    fn a_factored_bound_with_one_canonical_subject_needs_no_key_rule() {
        let input = key_input(":K", "SubClassOf(:K ObjectOneOf(:a :b))");
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let [a, b] = ["urn:test:a", "urn:test:b"].map(NamedIndividual::new);
        let canon = super::super::index::CanonMap::new_from_parts(
            vec![a.clone()],
            [(a, 0), (b, 0)].into_iter().collect(),
            None,
            0,
            0,
        );
        let Plan::Ready(red) = plan_with_keys(
            &axioms,
            None,
            Some(&canon),
            0,
            &mut || Ok::<(), ()>(()),
            &mut |_| true,
            KeyEncoding::Factored,
        )
        .unwrap() else {
            panic!("the key must be rewritten");
        };
        assert_eq!(key_rules(&red), 0);
        assert!(red.replaced[0] && !red.replaced[1]);
        assert_eq!(red.key_bounds.get(&0), Some(&1));
    }

    fn chosen_total(costs: &[KeyCost]) -> usize {
        costs.iter().fold(0usize, |total, cost| {
            total.saturating_add(cost.chosen().unwrap_or(usize::MAX))
        })
    }

    #[test]
    fn choosing_key_encodings_admits_its_order_and_polls() {
        let mut costs = keyed([cost(Some(100), Some(30)), cost(Some(900), Some(60))]);
        let ids = identity(costs.len());
        let refs: Vec<_> = ids.iter().collect();
        let mut poller = Poller {
            steps: 0,
            poll: &mut || Ok::<_, ()>(()),
        };
        let mut requested = 0;
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |bytes| {
                requested = requested.max(bytes);
                false
            },
        };
        let chosen = choose_key_encodings(
            &mut costs,
            &refs,
            KeyEncoding::Auto,
            200,
            &mut budget,
            &mut poller,
        );
        assert_eq!(chosen, Ok(false), "a refused order declines");
        assert_eq!(budget.held, 0);
        assert!(
            requested >= std::mem::size_of::<usize>(),
            "the order is admitted"
        );

        // a floor past the limit declines before the order is admitted
        let mut asked = false;
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |_| {
                asked = true;
                true
            },
        };
        let chosen = choose_key_encodings(
            &mut costs,
            &refs,
            KeyEncoding::Auto,
            89,
            &mut budget,
            &mut poller,
        );
        assert_eq!(chosen, Ok(false));
        assert!(!asked, "no order is made when the floor cannot fit");

        // distinct savings keep the structural tie-break out of the comparisons
        let mut wide = vec![cost(Some(10), Some(5)); 3 * POLL_WORK];
        for (at, c) in wide.iter_mut().enumerate() {
            c.at = at;
            c.pair = Some(10 + at);
        }
        let ids = identity(wide.len());
        let refs: Vec<_> = ids.iter().collect();
        let mut poller = Poller {
            steps: 0,
            poll: &mut || Err::<(), _>(()),
        };
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |_| true,
        };
        let limit = 5 * wide.len();
        assert_eq!(
            choose_key_encodings(
                &mut wide,
                &refs,
                KeyEncoding::Auto,
                limit,
                &mut budget,
                &mut poller
            ),
            Err(()),
            "the choice polls for stops"
        );
    }

    #[test]
    fn the_key_table_admits_its_bytes_and_declines_cleanly() {
        let mut input = String::from("Prefix(:=<urn:test:>) Ontology(");
        for i in 0..3 * POLL_WORK {
            input.push_str(&format!(" HasKey(:K{i} (:p) ())"));
        }
        input.push(')');
        let doc = crate::ofn_read::parse(&input).unwrap();
        let axioms: Vec<_> = doc.axioms.iter().map(|ax| &ax.kind).collect();
        let keys = axioms.len();
        let bounds = KeyBounds::new();
        let mut poller = Poller {
            steps: 0,
            poll: &mut || Ok::<_, ()>(()),
        };
        let mut requested = 0;
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |bytes| {
                requested = requested.max(bytes);
                true
            },
        };
        let empty_cols = KeyColumns::new();
        let inds: Vec<NamedIndividual> = (0..4)
            .map(|i| NamedIndividual::new(format!("urn:test:i{i}")))
            .collect();
        let ind_refs: Vec<&NamedIndividual> = inds.iter().collect();
        let (table, bytes) = key_table_polled(
            &axioms,
            &bounds,
            &empty_cols,
            None,
            &ind_refs,
            4,
            keys,
            &mut budget,
            &mut poller,
        )
        .unwrap()
        .expect("the table is admitted");
        assert_eq!(table.len(), keys);
        assert_eq!(bytes, keys * std::mem::size_of::<KeyCost>());
        assert_eq!(budget.held, bytes);
        assert!(
            requested >= bytes,
            "the table is admitted before it is filled"
        );
        assert!(
            table
                .iter()
                .enumerate()
                .all(|(at, c)| *c == KeyCost::object(at, 4, 4, 1))
        );

        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |_| false,
        };
        assert!(
            key_table_polled(
                &axioms,
                &bounds,
                &empty_cols,
                None,
                &ind_refs,
                4,
                keys,
                &mut budget,
                &mut poller,
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(budget.held, 0);

        let mut poller = Poller {
            steps: 0,
            poll: &mut || Err::<(), _>(()),
        };
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |_| true,
        };
        assert!(
            key_table_polled(
                &axioms,
                &bounds,
                &empty_cols,
                None,
                &[],
                4,
                keys,
                &mut budget,
                &mut poller,
            )
            .is_err(),
            "filling the table polls for stops"
        );
    }

    fn cost(pair: Option<usize>, factored: Option<usize>) -> KeyCost {
        KeyCost {
            at: 0,
            pair,
            factored,
            can_factor: true,
            use_factored: false,
        }
    }

    /// Gives each cost the position of its key in `identity`.
    fn keyed<const N: usize>(mut costs: [KeyCost; N]) -> [KeyCost; N] {
        for (at, cost) in costs.iter_mut().enumerate() {
            cost.at = at;
        }
        costs
    }

    /// Distinct key axioms whose structural order runs against their position.
    fn identity(len: usize) -> Vec<AxiomKind> {
        (0..len)
            .map(|i| {
                AxiomKind::HasKey(
                    ClassExpression::Class(Class::new(format!("urn:test:K{:05}", len - i))),
                    [ObjectPropertyExpression::Property(ObjectProperty::new(
                        "urn:test:p",
                    ))]
                    .into(),
                    BTreeSet::new(),
                )
            })
            .collect()
    }

    fn choose(costs: &mut [KeyCost], encoding: KeyEncoding, limit: usize) -> bool {
        let ids = identity(costs.iter().map(|c| c.at + 1).max().unwrap_or(0));
        let refs: Vec<_> = ids.iter().collect();
        let mut poller = Poller {
            steps: 0,
            poll: &mut || Ok::<_, ()>(()),
        };
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |_| true,
        };
        let ok =
            choose_key_encodings(costs, &refs, encoding, limit, &mut budget, &mut poller).unwrap();
        assert_eq!(budget.held, 0, "the move order is released");
        ok
    }

    #[test]
    fn equal_savings_move_the_structurally_smaller_key_in_any_order() {
        // the key at position 1 has the smaller axiom, so it moves whatever the order
        let base = keyed([cost(Some(10), Some(5)), cost(Some(10), Some(5))]);
        for order in [[0, 1], [1, 0]] {
            let mut costs = [base[order[0]], base[order[1]]];
            assert!(choose(&mut costs, KeyEncoding::Auto, 15));
            let moved: Vec<_> = costs
                .iter()
                .filter(|c| c.use_factored)
                .map(|c| c.at)
                .collect();
            assert_eq!(moved, [1], "{order:?}");
        }
    }

    /// The classes of the keys that a plan factored.
    fn factored_classes(axioms: &[&AxiomKind], red: &Reduction) -> BTreeSet<ClassExpression> {
        let mut classes = BTreeSet::new();
        for (ax, &origin) in red.axioms.iter().zip(&red.origin) {
            if let AxiomKind::SubClassOf(ClassExpression::ObjectOneOf(_), ClassExpression::Class(n)) =
                ax
                && n.as_str().starts_with(&format!("{PREFIX}n"))
                && let AxiomKind::HasKey(c, ..) = axioms[origin]
            {
                classes.insert(c.clone());
            }
        }
        classes
    }

    fn key_doc(head: &str, keys: &[&str], names: usize) -> Vec<Axiom> {
        let mut input =
            format!("Prefix(:=<urn:test:>) Ontology(SubClassOf(:Z ObjectUnionOf(:X :Y)) {head}");
        for k in keys {
            input.push(' ');
            input.push_str(k);
        }
        for i in 0..names {
            input.push_str(&format!(" Declaration(NamedIndividual(:i{i}))"));
        }
        input.push(')');
        crate::ofn_read::parse(&input).unwrap().axioms
    }

    #[test]
    fn reordering_equal_keys_factors_the_same_key() {
        // six names and one property make 110 pair and 18 factored inclusions per key,
        // and a limit of 200 moves exactly one of the two keys
        let keys = ["HasKey(:K (:p) ())", "HasKey(:L (:p) ())"];
        let mut chosen = Vec::new();
        for order in [[0, 1], [1, 0]] {
            let doc = key_doc("", &[keys[order[0]], keys[order[1]]], 6);
            let axioms: Vec<_> = doc.iter().map(|a| &a.kind).collect();
            let Plan::Ready(red) =
                encoded_plan(&axioms, Some(200 * AXIOM_BYTES), KeyEncoding::Auto)
            else {
                panic!("one move admits the keys");
            };
            let classes = factored_classes(&axioms, &red);
            assert_eq!(classes.len(), 1, "{order:?}");
            chosen.push(classes);
        }
        assert_eq!(chosen[0], chosen[1]);
    }

    #[test]
    fn competing_key_bounds_take_the_fewest_subjects_in_any_order() {
        let all = (0..8)
            .map(|i| format!(":i{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let wide = format!("SubClassOf(:K ObjectOneOf({all}))");
        let narrow = "SubClassOf(:K ObjectOneOf(:i0 :i1 :i2))".to_owned();
        let same = "EquivalentClasses(:K ObjectOneOf(:i0 :i1 :i2))".to_owned();
        let narrow_rules = object_key_axiom_count(3, 8, 1).unwrap();
        for (first, second) in [
            (&wide, &narrow),
            (&narrow, &wide),
            (&narrow, &same),
            (&same, &narrow),
        ] {
            let doc = key_doc(&format!("{first} {second}"), &["HasKey(:K (:p) ())"], 8);
            let axioms: Vec<_> = doc.iter().map(|a| &a.kind).collect();
            // 100 inclusions admit the pair key over three subjects but not over eight
            let Plan::Ready(red) =
                encoded_plan(&axioms, Some(100 * AXIOM_BYTES), KeyEncoding::Auto)
            else {
                panic!("the narrow bound admits the key: {first} {second}");
            };
            assert!(
                factored_classes(&axioms, &red).is_empty(),
                "{first} {second}"
            );
            assert_eq!(inclusions_of(&red, 3), narrow_rules, "{first} {second}");
            let origin = *red.key_bounds.get(&3).expect("the key records its bound");
            // equal subject lists go to the structurally smaller bounding axiom
            let kind = |text: &str| key_doc(text, &[], 0)[1].kind.clone();
            let expected = if [first, second].contains(&&same) {
                kind(&narrow).min(kind(&same))
            } else {
                kind(&narrow)
            };
            assert_eq!(*axioms[origin], expected, "{first} {second}");
        }
    }

    #[test]
    fn a_known_refusal_stops_collecting_later_bounds() {
        // 200 names: the unbounded key needs at least 600 inclusions, and the bounded key
        // has 150 subjects
        let bound = (0..150)
            .map(|i| format!(":i{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let head = format!("SubClassOf(:L ObjectOneOf({bound}))");
        let keys = ["HasKey(:K (:p) ())", "HasKey(:L (:q) ())"];
        let mut calls = Vec::new();
        for order in [[0, 1], [1, 0]] {
            let doc = key_doc(&head, &[keys[order[0]], keys[order[1]]], 200);
            let axioms: Vec<_> = doc.iter().map(|a| &a.kind).collect();
            let mut admitted = 0usize;
            let plan = plan_with_keys(
                &axioms,
                Some(599 * AXIOM_BYTES),
                None,
                0,
                &mut || Ok::<(), ()>(()),
                &mut |_| {
                    admitted += 1;
                    true
                },
                KeyEncoding::Auto,
            )
            .unwrap();
            assert!(matches!(plan, Plan::Declined), "{order:?}");
            calls.push(admitted);
        }
        assert!(
            calls[1] >= calls[0] + 150,
            "the refusal after the first key must not collect the later bound: {calls:?}"
        );
    }

    const ORDERS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];

    fn test_names(len: usize) -> BTreeSet<Individual> {
        (0..len)
            .map(|i| Individual::named(format!("urn:test:i{i:03}")))
            .collect()
    }

    /// Selects the bound of `key` among the bounds that `axioms` index, and returns the
    /// selected origin and subject count, or `None` when `admit` refuses the selection.
    fn select_with(
        axioms: &[&AxiomKind],
        key: &ClassExpression,
        admit: &mut dyn FnMut(usize) -> bool,
    ) -> Option<(Option<usize>, usize)> {
        let mut poller = Poller {
            steps: 0,
            poll: &mut || Ok::<_, ()>(()),
        };
        let mut bounds = KeyBounds::new();
        let mut index_budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |_| true,
        };
        for (i, &k) in axioms.iter().enumerate() {
            assert!(index_key_bounds(k, i, &mut bounds, &mut index_budget, &mut poller).unwrap());
        }
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut |n| admit(n),
        };
        match select_key_bound(key, axioms, &bounds, None, &mut budget, &mut poller).unwrap() {
            Err(()) => {
                assert_eq!(budget.held, 0, "a refusal releases the selection's scratch");
                None
            }
            Ok(None) => panic!("the key has a bound"),
            Ok(Some(selected)) => {
                assert_eq!(
                    budget.held, selected.bytes,
                    "only the selected list stays held"
                );
                Some((selected.bound.origin, selected.subjects.len()))
            }
        }
    }

    #[test]
    fn competing_bounds_ask_for_the_same_memory_in_any_order() {
        let key = ClassExpression::Class(Class::new("urn:test:K"));
        let bound =
            |len| AxiomKind::SubClassOf(key.clone(), ClassExpression::ObjectOneOf(test_names(len)));
        let all = [bound(1), bound(127), bound(128)];
        // a selection that keeps the 128-name list while it collects the 127-name list
        // asks for more than this, and one that counts before it collects does not
        let ptr = std::mem::size_of::<&NamedIndividual>();
        let cap = btree_set_bytes::<&NamedIndividual>(128) + 129 * ptr;
        let mut peaks = BTreeSet::new();
        for order in ORDERS {
            let axioms: Vec<&AxiomKind> = order.iter().map(|&i| &all[i]).collect();
            let mut peak = 0;
            let selected = select_with(&axioms, &key, &mut |n| {
                peak = peak.max(n);
                n <= cap
            });
            let Some((Some(origin), subjects)) = selected else {
                panic!("the cap admits the selection: {order:?}");
            };
            assert_eq!(subjects, 1, "{order:?}");
            assert_eq!(*axioms[origin], all[0], "{order:?}");
            peaks.insert(peak);
        }
        assert_eq!(
            peaks.len(),
            1,
            "every order asks for the same peak: {peaks:?}"
        );
    }

    #[test]
    fn competing_bounds_admit_the_plan_in_any_order_under_a_fixed_cap() {
        let set = |len: usize| {
            (0..len)
                .map(|i| format!(":i{i}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let bounds = [1, 127, 128].map(|len| format!("SubClassOf(:K ObjectOneOf({}))", set(len)));
        let singleton = key_doc(&bounds[0], &[], 0)[1].kind.clone();
        let run = |order: [usize; 3], cap: usize| {
            let head = order.map(|i| bounds[i].as_str()).join(" ");
            let doc = key_doc(&head, &["HasKey(:K (:p) ())"], 128);
            let axioms: Vec<_> = doc.iter().map(|a| &a.kind).collect();
            let mut peak = 0;
            let plan = plan_with_keys(
                &axioms,
                None,
                None,
                0,
                &mut || Ok::<(), ()>(()),
                &mut |n| {
                    peak = peak.max(n);
                    n <= cap
                },
                KeyEncoding::Auto,
            )
            .unwrap();
            let recorded = match &plan {
                Plan::Ready(red) => Some(red.key_bounds.get(&4).map(|&o| axioms[o].clone())),
                _ => None,
            };
            (recorded, peak)
        };
        // the peak of the order that the old selection admitted with the least memory
        let (recorded, cap) = run([0, 1, 2], usize::MAX);
        assert_eq!(recorded, Some(Some(singleton.clone())));
        for order in ORDERS {
            let (recorded, peak) = run(order, cap);
            assert_eq!(recorded, Some(Some(singleton.clone())), "{order:?}");
            assert_eq!(peak, cap, "{order:?}");
        }
    }

    #[test]
    fn equal_counts_take_the_smaller_list_and_then_the_own_enumeration() {
        let key = ClassExpression::Class(Class::new("urn:test:K"));
        let one_of = |names: [&str; 3]| {
            ClassExpression::ObjectOneOf(
                names
                    .iter()
                    .map(|n| Individual::named(format!("urn:test:{n}")))
                    .collect(),
            )
        };
        let low = AxiomKind::SubClassOf(key.clone(), one_of(["a", "b", "c"]));
        let high = AxiomKind::SubClassOf(key.clone(), one_of(["a", "b", "d"]));
        for axioms in [[&low, &high], [&high, &low]] {
            let (origin, subjects) = select_with(&axioms, &key, &mut |_| true).unwrap();
            assert_eq!(subjects, 3);
            assert_eq!(*axioms[origin.unwrap()], low);
        }
        let own: ClassExpression =
            ClassExpression::ObjectIntersectionOf([key.clone(), one_of(["a", "b", "c"])].into());
        let same = AxiomKind::SubClassOf(own.clone(), one_of(["a", "b", "c"]));
        for axioms in [[&same, &high], [&high, &same]] {
            let (origin, subjects) = select_with(&axioms, &own, &mut |_| true).unwrap();
            assert_eq!(
                (origin, subjects),
                (None, 3),
                "the own enumeration wins a tie"
            );
        }
    }

    /// A union of `width` shared classes and a last class of its own.
    fn wide_union(width: usize, own: &str) -> ClassExpression {
        ClassExpression::ObjectUnionOf(
            (0..width)
                .map(|i| ClassExpression::Class(Class::new(format!("urn:test:C{i:05}"))))
                .chain([ClassExpression::Class(Class::new(format!(
                    "urn:test:Z{own}"
                )))])
                .collect(),
        )
    }

    #[test]
    fn a_wide_key_tie_polls_inside_its_comparison() {
        let run = |width: usize, fail_at: usize| {
            let p = ObjectPropertyExpression::Property(ObjectProperty::new("urn:test:p"));
            let keys = ["1", "2"].map(|own| {
                AxiomKind::HasKey(wide_union(width, own), [p.clone()].into(), BTreeSet::new())
            });
            let refs: Vec<_> = keys.iter().collect();
            let mut costs = keyed([cost(Some(10), Some(5)), cost(Some(10), Some(5))]);
            let mut polls = 0usize;
            let mut poll = || {
                polls += 1;
                if polls == fail_at { Err(()) } else { Ok(()) }
            };
            let mut poller = Poller {
                steps: 0,
                poll: &mut poll,
            };
            let mut budget = PlanBudget {
                live_base: 0,
                held: 0,
                admit: &mut |_| true,
            };
            let result = choose_key_encodings(
                &mut costs,
                &refs,
                KeyEncoding::Auto,
                15,
                &mut budget,
                &mut poller,
            );
            (result, polls)
        };
        let (narrow, base) = run(1, usize::MAX);
        assert_eq!(narrow, Ok(true));
        let width = 64 * POLL_WORK;
        let (wide, polls) = run(width, usize::MAX);
        assert_eq!(wide, Ok(true));
        assert!(polls >= base + 60, "the tie polls: {base} {polls}");
        assert_eq!(
            run(width, base + 2).0,
            Err(()),
            "a stop inside the tie ends the choice"
        );
    }

    #[test]
    fn a_wide_bound_tie_polls_inside_its_comparison() {
        let key = ClassExpression::Class(Class::new("urn:test:K"));
        let run = |width: usize, fail_at: usize| {
            let axioms = ["1", "2"].map(|own| {
                AxiomKind::SubClassOf(
                    key.clone(),
                    ClassExpression::ObjectIntersectionOf(
                        [
                            ClassExpression::ObjectOneOf(test_names(2)),
                            wide_union(width, own),
                        ]
                        .into(),
                    ),
                )
            });
            let refs: Vec<_> = axioms.iter().collect();
            let mut bounds = KeyBounds::new();
            let mut index_poller = Poller {
                steps: 0,
                poll: &mut || Ok::<_, ()>(()),
            };
            let mut budget = PlanBudget {
                live_base: 0,
                held: 0,
                admit: &mut |_| true,
            };
            for (i, &k) in refs.iter().enumerate() {
                assert!(
                    index_key_bounds(k, i, &mut bounds, &mut budget, &mut index_poller).unwrap()
                );
            }
            let mut polls = 0usize;
            let mut poll = || {
                polls += 1;
                if polls == fail_at { Err(()) } else { Ok(()) }
            };
            let mut poller = Poller {
                steps: 0,
                poll: &mut poll,
            };
            let result = select_key_bound(&key, &refs, &bounds, None, &mut budget, &mut poller)
                .map(|r| r.map(|s| s.map(|s| (s.bound.origin, s.subjects.len()))));
            (result, polls)
        };
        let (narrow, base) = run(1, usize::MAX);
        assert_eq!(narrow, Ok(Ok(Some((Some(0), 2)))));
        let width = 64 * POLL_WORK;
        let (wide, polls) = run(width, usize::MAX);
        assert_eq!(wide, Ok(Ok(Some((Some(0), 2)))));
        assert!(polls >= base + 60, "the tie polls: {base} {polls}");
        assert_eq!(
            run(width, base + 2).0,
            Err(()),
            "a stop inside the tie ends the selection"
        );
    }

    #[test]
    fn polled_orders_match_the_derived_orders() {
        let doc = crate::ofn_read::parse(
            "Prefix(:=<urn:test:>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Ontology(
            Declaration(ObjectProperty(:p)) Declaration(ObjectProperty(:q))
            Declaration(DataProperty(:d)) Declaration(DataProperty(:e))
            SubClassOf(:X :A) SubClassOf(:X :B)
            SubClassOf(:X ObjectIntersectionOf(:A :B)) SubClassOf(:X ObjectIntersectionOf(:A :C))
            SubClassOf(:X ObjectUnionOf(:A :B)) SubClassOf(:X ObjectUnionOf(:A ObjectIntersectionOf(:B :C)))
            SubClassOf(:X ObjectComplementOf(:A)) SubClassOf(:X ObjectComplementOf(:B))
            SubClassOf(:X ObjectOneOf(:a :b)) SubClassOf(:X ObjectOneOf(:a))
            SubClassOf(:X ObjectSomeValuesFrom(:p :A)) SubClassOf(:X ObjectSomeValuesFrom(:q :A))
            SubClassOf(:X ObjectSomeValuesFrom(:p :B))
            SubClassOf(:X ObjectAllValuesFrom(:p :A)) SubClassOf(:X ObjectAllValuesFrom(ObjectInverseOf(:p) :A))
            SubClassOf(:X ObjectHasValue(:p :a)) SubClassOf(:X ObjectHasValue(:p :b))
            SubClassOf(:X ObjectHasSelf(:p)) SubClassOf(:X ObjectHasSelf(:q))
            SubClassOf(:X ObjectMinCardinality(1 :p)) SubClassOf(:X ObjectMinCardinality(1 :p :A))
            SubClassOf(:X ObjectMinCardinality(2 :p :A))
            SubClassOf(:X ObjectMaxCardinality(1 :p :A)) SubClassOf(:X ObjectMaxCardinality(1 :p :B))
            SubClassOf(:X ObjectExactCardinality(1 :q :A)) SubClassOf(:X ObjectExactCardinality(1 :q))
            SubClassOf(:X DataSomeValuesFrom(:d xsd:integer)) SubClassOf(:X DataSomeValuesFrom(:e xsd:integer))
            SubClassOf(:X DataSomeValuesFrom(:d DataIntersectionOf(xsd:integer xsd:decimal)))
            SubClassOf(:X DataSomeValuesFrom(:d DataUnionOf(xsd:integer xsd:string)))
            SubClassOf(:X DataSomeValuesFrom(:d DataUnionOf(xsd:integer xsd:boolean)))
            SubClassOf(:X DataSomeValuesFrom(:d DataComplementOf(xsd:integer)))
            SubClassOf(:X DataSomeValuesFrom(:d DataOneOf(\"a\" \"b\")))
            SubClassOf(:X DataSomeValuesFrom(:d DataOneOf(\"a\")))
            SubClassOf(:X DataSomeValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"1\"^^xsd:integer)))
            SubClassOf(:X DataSomeValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"2\"^^xsd:integer)))
            SubClassOf(:X DataAllValuesFrom(:d xsd:integer))
            SubClassOf(:X DataHasValue(:d \"1\"^^xsd:integer)) SubClassOf(:X DataHasValue(:d \"2\"^^xsd:integer))
            SubClassOf(:X DataMinCardinality(1 :d)) SubClassOf(:X DataMinCardinality(1 :d xsd:integer))
            SubClassOf(:X DataMaxCardinality(1 :d xsd:string)) SubClassOf(:X DataMaxCardinality(1 :d xsd:integer))
            SubClassOf(:X DataExactCardinality(2 :d)) SubClassOf(:X DataExactCardinality(1 :e))
            SubClassOf(:A :X) EquivalentClasses(:A :B) EquivalentClasses(:A :B :C) EquivalentClasses(:A :C)
            HasKey(:K (:p) ()) HasKey(:K (:p :q) ()) HasKey(:K (:q) ()) HasKey(:K (:p) (:d))
            HasKey(:K () (:d :e)) HasKey(:L (:p) ())
            )",
        )
        .unwrap()
        .axioms;
        let kinds: Vec<_> = doc
            .iter()
            .map(|a| &a.kind)
            .filter(|k| {
                matches!(
                    k,
                    AxiomKind::SubClassOf(..)
                        | AxiomKind::EquivalentClasses(_)
                        | AxiomKind::HasKey(..)
                )
            })
            .collect();
        let classes: Vec<_> = kinds
            .iter()
            .filter_map(|k| match k {
                AxiomKind::SubClassOf(_, sup) => Some(sup),
                _ => None,
            })
            .collect();
        let ranges: Vec<_> = classes
            .iter()
            .filter_map(|c| match c {
                ClassExpression::DataSomeValuesFrom(_, r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!((classes.len(), ranges.len(), kinds.len()), (46, 10, 55));
        let mut poller = Poller {
            steps: 0,
            poll: &mut || Ok::<_, ()>(()),
        };
        for &a in &classes {
            for &b in &classes {
                assert_eq!(
                    cmp_ce_polled(a, b, &mut poller),
                    Ok(a.cmp(b)),
                    "{a:?} {b:?}"
                );
            }
        }
        for &a in &ranges {
            for &b in &ranges {
                assert_eq!(
                    cmp_dr_polled(a, b, &mut poller),
                    Ok(a.cmp(b)),
                    "{a:?} {b:?}"
                );
            }
        }
        for &a in &kinds {
            for &b in &kinds {
                assert_eq!(
                    cmp_axiom_polled(a, b, &mut poller),
                    Ok(a.cmp(b)),
                    "{a:?} {b:?}"
                );
            }
        }
    }

    #[test]
    fn the_move_order_polls_while_it_sorts() {
        let len = 8 * POLL_WORK;
        let ids = identity(len);
        let refs: Vec<_> = ids.iter().collect();
        // distinct savings keep the structural tie-break out of the comparisons
        let fresh = || {
            let mut costs = vec![cost(Some(10), Some(5)); len];
            for (at, c) in costs.iter_mut().enumerate() {
                c.at = at;
                c.pair = Some(10 + at);
            }
            costs
        };
        // one move fits, so the sort is the only long step after the order is filled
        let limit = 10 * len + len * (len - 1) / 2 - (len + 4);
        let run = |fail_at: usize| {
            let mut polls = 0usize;
            let mut poll = || {
                polls += 1;
                if polls == fail_at { Err(()) } else { Ok(()) }
            };
            let mut poller = Poller {
                steps: 0,
                poll: &mut poll,
            };
            let mut budget = PlanBudget {
                live_base: 0,
                held: 0,
                admit: &mut |_| true,
            };
            let mut costs = fresh();
            let result = choose_key_encodings(
                &mut costs,
                &refs,
                KeyEncoding::Auto,
                limit,
                &mut budget,
                &mut poller,
            );
            (result, polls)
        };
        let (done, polls) = run(usize::MAX);
        assert_eq!(done, Ok(true));
        let filled = 3 * len / POLL_WORK + 3;
        assert!(polls > filled + 8, "the sort polls: {polls}");
        assert_eq!(
            run(filled).0,
            Err(()),
            "a stop during the sort ends the choice"
        );
    }

    #[test]
    fn key_encodings_keep_pairs_that_fit_and_move_the_largest_savings_first() {
        let base = keyed([
            cost(Some(100), Some(30)),
            cost(Some(900), Some(60)),
            cost(Some(50), Some(80)),
            cost(None, Some(40)),
            cost(Some(0), Some(0)),
        ]);
        let mut all_fit = base;
        all_fit[3] = KeyCost {
            at: 3,
            ..cost(Some(10), Some(40))
        };
        assert!(choose(&mut all_fit, KeyEncoding::Auto, 1_100));
        assert!(all_fit.iter().all(|c| !c.use_factored), "{all_fit:?}");

        // the overflowing key moves first, then the 900-inclusion key, and the cheap pair
        // keys stay paired
        let mut costs = base;
        assert!(choose(&mut costs, KeyEncoding::Auto, 300));
        let moved: Vec<_> = costs.iter().map(|c| c.use_factored).collect();
        assert_eq!(moved, [false, true, false, true, false]);
        assert_eq!(chosen_total(&costs), 100 + 60 + 50 + 40);

        // the same keys in the opposite order make the same choices
        let mut reversed = base;
        reversed.reverse();
        assert!(choose(&mut reversed, KeyEncoding::Auto, 300));
        let mut back: Vec<_> = reversed.iter().map(|c| c.use_factored).collect();
        back.reverse();
        assert_eq!(back, moved);

        let mut tight = base;
        assert!(!choose(
            &mut tight,
            KeyEncoding::Auto,
            30 + 60 + 50 + 40 - 1
        ));
        let mut forced = base;
        assert!(!choose(&mut forced, KeyEncoding::Pair, usize::MAX - 1));
        let mut forced = base;
        assert!(choose(&mut forced, KeyEncoding::Factored, 210));
        assert!(forced.iter().all(|c| c.use_factored));
        assert!(!choose(&mut forced, KeyEncoding::Factored, 209));
    }

    #[test]
    fn mixed_keys_choose_their_encodings_per_key() {
        let mut input = String::from(
            "Prefix(:=<urn:test:>) Ontology(
             SubClassOf(:Z ObjectUnionOf(:X :Y))
             HasKey(:K (:p) ())
             SubClassOf(:K ObjectOneOf(:a :b :c))
             HasKey(:L (:p :q) ())",
        );
        for i in 0..64 {
            input.push_str(&format!(" Declaration(NamedIndividual(:i{i}))"));
        }
        input.push(')');
        let doc = crate::ofn_read::parse(&input).unwrap();
        let axioms: Vec<_> = doc.axioms.iter().map(|ax| &ax.kind).collect();
        let n = 67;
        let bounded = object_key_axiom_count(3, n, 1).unwrap();
        let wide = factored_key_count(n, n, 2).unwrap();
        assert!(object_key_axiom_count(n, n, 2).unwrap() > KEY_AXIOMS);
        let Plan::Ready(red) = encoded_plan(&axioms, None, KeyEncoding::Auto) else {
            panic!("the mixed keys must be admitted");
        };
        assert!(paired_key(&red, 0) && !factored_key(&red, 0));
        assert!(factored_key(&red, 1) && !paired_key(&red, 1));
        assert_eq!(inclusions_of(&red, 1), bounded);
        assert_eq!(inclusions_of(&red, 3), wide);
        assert_eq!(red.key_bounds.get(&1), Some(&2));

        // the exact allowance keeps the mixed choice, one inclusion less also moves the
        // bounded key, and less than both factored keys declines
        let exact = (bounded + wide) * AXIOM_BYTES;
        let Plan::Ready(red) = encoded_plan(&axioms, Some(exact), KeyEncoding::Auto) else {
            panic!("the exact allowance must admit the mixed keys");
        };
        assert!(paired_key(&red, 0) && factored_key(&red, 1));
        let Plan::Ready(red) = encoded_plan(&axioms, Some(exact - AXIOM_BYTES), KeyEncoding::Auto)
        else {
            panic!("a smaller allowance must factor both keys");
        };
        assert!(factored_key(&red, 0) && factored_key(&red, 1));
        let both = factored_key_count(3, n, 1).unwrap() + wide;
        assert!(matches!(
            encoded_plan(&axioms, Some((both - 1) * AXIOM_BYTES), KeyEncoding::Auto),
            Plan::Declined
        ));
        assert!(matches!(
            encoded_plan(&axioms, None, KeyEncoding::Pair),
            Plan::Declined
        ));
        let Plan::Ready(red) = encoded_plan(&axioms, None, KeyEncoding::Factored) else {
            panic!("forced factoring must admit both keys");
        };
        assert!(factored_key(&red, 0) && factored_key(&red, 1));
        assert_eq!(inclusions_of(&red, 1), factored_key_count(3, n, 1).unwrap());
    }

    fn inclusions_of(red: &Reduction, origin: usize) -> usize {
        red.axioms
            .iter()
            .zip(&red.origin)
            .filter(|(ax, i)| **i == origin && matches!(ax, AxiomKind::SubClassOf(..)))
            .count()
    }

    #[test]
    fn a_small_key_keeps_the_pair_encoding_by_default() {
        let input = key_input(":K", "");
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let Plan::Ready(red) = encoded_plan(&axioms, None, KeyEncoding::Auto) else {
            panic!("the key must be rewritten");
        };
        assert!(paired_key(&red, 0) && !factored_key(&red, 0));
        assert_eq!(key_rules(&red), object_key_axiom_count(4, 4, 2).unwrap());
    }

    #[test]
    fn object_key_axiom_limit_counts_each_key_at_its_factored_size() {
        let mut input = String::from(
            "Prefix(:=<urn:test:>) Ontology(
             SubClassOf(:Z ObjectUnionOf(:X :Y))
             HasKey(:K (:p :q) ())
             HasKey(:L (:p) ())",
        );
        for i in 0..64 {
            input.push_str(&format!(" Declaration(NamedIndividual(:i{i}))"));
        }
        input.push(')');
        let doc = crate::ofn_read::parse(&input).unwrap();
        let axioms: Vec<_> = doc.axioms.iter().map(|ax| &ax.kind).collect();
        let generated = 64 * (4 + 3);
        assert!(matches!(
            factored_plan(&axioms, Some((generated - 1) * AXIOM_BYTES)),
            Plan::Declined
        ));
        let Plan::Ready(red) = factored_plan(&axioms, Some(generated * AXIOM_BYTES)) else {
            panic!("the exact allowance must admit both factored keys");
        };
        let inclusions = |origin| {
            red.axioms
                .iter()
                .zip(&red.origin)
                .filter(|(ax, i)| **i == origin && matches!(ax, AxiomKind::SubClassOf(..)))
                .count()
        };
        assert_eq!(inclusions(1), 64 * 4);
        assert_eq!(inclusions(2), 64 * 3);
        assert_eq!(red.replaced.iter().filter(|&&r| r).count(), 2);
    }

    #[test]
    fn object_keys_mark_only_original_named_individuals() {
        let input = crate::ofn_read::parse(
            "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology(
             SubClassOf(:Z ObjectUnionOf(:X :Y))
             HasKey(:K (:p) ())
             Declaration(NamedIndividual(:a))
             ObjectPropertyAssertion(:p :b _:w)
             SubClassOf(:X ObjectAllValuesFrom(owl:topObjectProperty :Y))
             )",
        )
        .unwrap();
        let axioms: Vec<_> = input.axioms.iter().map(|ax| &ax.kind).collect();
        let Plan::Ready(red) = factored_plan(&axioms, None) else {
            panic!("the key and universal property must be rewritten");
        };
        assert_eq!(red.hub, Some(NamedIndividual::new(HUB_IRI)));
        let key_inclusions: Vec<_> = red
            .axioms
            .iter()
            .zip(&red.origin)
            .filter_map(|(ax, &i)| match ax {
                AxiomKind::SubClassOf(lhs, rhs) if i == 1 => Some((lhs, rhs)),
                _ => None,
            })
            .collect();
        assert_eq!(key_inclusions.len(), 6);
        let named = ClassExpression::Class(Class::new(format!("{PREFIX}n0")));
        for i in ["urn:test:a", "urn:test:b"] {
            let singleton = ClassExpression::ObjectOneOf([Individual::named(i)].into());
            assert!(key_inclusions.contains(&(&singleton, &named)));
            assert!(key_inclusions.iter().any(|(_, rhs)| **rhs == singleton));
        }
    }

    #[test]
    fn an_upper_bound_below_the_domain_makes_the_universal_filler_empty() {
        use ClassExpression as C;
        let doc = crate::ofn_read::parse(
            "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
             Ontology(
               SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(owl:topObjectProperty)
                   ObjectComplementOf(:A)) ObjectOneOf(:a :b))
               SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :B) owl:Nothing)
             )",
        )
        .unwrap();
        let mut axioms: Vec<_> = doc.axioms.iter().map(|axiom| &axiom.kind).collect();
        let all_are_a =
            AxiomKind::SubClassOf(C::Class(Class::thing()), C::Class(Class::new("urn:test:A")));
        let b_is_empty = AxiomKind::SubClassOf(
            C::Class(Class::new("urn:test:B")),
            C::Class(Class::nothing()),
        );
        let unreduced_nominal = plan(&axioms, None, None).unwrap();
        assert!(unreduced_nominal.hub.is_some());
        assert!(!unreduced_nominal.axioms.contains(&all_are_a));
        assert!(unreduced_nominal.axioms.contains(&b_is_empty));

        let difference = AxiomKind::DifferentIndividuals(
            ["c", "d", "e"]
                .map(|i| Individual::named(format!("urn:test:{i}")))
                .into(),
        );
        axioms.push(&difference);
        let rewritten = plan(&axioms, None, None).unwrap();
        assert!(rewritten.hub.is_none());
        assert!(rewritten.axioms.contains(&all_are_a));
        assert!(rewritten.axioms.contains(&b_is_empty));
        assert!(rewritten.all(&axioms).contains(&&difference));
    }

    #[test]
    fn universal_bound_keeps_equal_size_and_counts_distinct_and_anonymous_inequalities() {
        use ClassExpression as C;
        let doc = crate::ofn_read::parse(
            "Prefix(:=<urn:test:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
             Ontology(
               SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty ObjectComplementOf(:A))
                   ObjectOneOf(:a :b))
             )",
        )
        .unwrap();
        let base: Vec<_> = doc.axioms.iter().map(|axiom| &axiom.kind).collect();
        let all_are_a =
            AxiomKind::SubClassOf(C::Class(Class::thing()), C::Class(Class::new("urn:test:A")));

        // Nominal size 2 equals 2 distinct individuals: strict `<` must keep the axiom and hub.
        let two = AxiomKind::DifferentIndividuals(
            ["c", "d"]
                .map(|i| Individual::named(format!("urn:test:{i}")))
                .into(),
        );
        let mut eq_size = base.clone();
        eq_size.push(&two);
        let kept = plan(&eq_size, None, None).unwrap();
        assert!(kept.hub.is_some());
        assert!(!kept.axioms.contains(&all_are_a));

        // Repeated member in DifferentIndividuals(:c :c :d) yields only 2 distinct members.
        let repeated = AxiomKind::DifferentIndividuals(
            ["c", "c", "d"]
                .map(|i| Individual::named(format!("urn:test:{i}")))
                .into(),
        );
        let mut with_repeat = base.clone();
        with_repeat.push(&repeated);
        let kept_repeat = plan(&with_repeat, None, None).unwrap();
        assert!(kept_repeat.hub.is_some());
        assert!(!kept_repeat.axioms.contains(&all_are_a));

        // Three distinct anonymous individuals force min_domain >= 3 > 2 and rewrite the axiom.
        let anon_three = AxiomKind::DifferentIndividuals(
            ["b1", "b2", "b3"]
                .map(|i| Individual::Anonymous(AnonymousIndividual::new(i)))
                .into(),
        );
        let mut with_anon = base;
        with_anon.push(&anon_three);
        let rewritten_anon = plan(&with_anon, None, None).unwrap();
        assert!(rewritten_anon.hub.is_none());
        assert!(rewritten_anon.axioms.contains(&all_are_a));
        assert!(rewritten_anon.all(&with_anon).contains(&&anon_three));
    }

    #[test]
    fn polled_hash_and_eq_match_structural_eq_and_stop_on_poll_error() {
        let a = ClassExpression::Class(Class::new("urn:t:A"));
        let b = ClassExpression::Class(Class::new("urn:t:B"));
        let p = ObjectPropertyExpression::Property(ObjectProperty::new("urn:t:p"));
        let dp = DataProperty::new("urn:t:dp");
        let dt = Datatype::new("http://www.w3.org/2001/XMLSchema#integer");
        let lit = Literal::simple("42");
        let dr1 = DataRange::IntersectionOf(
            [
                DataRange::Datatype(dt.clone()),
                DataRange::OneOf([lit.clone()].into()),
                DataRange::DatatypeRestriction(
                    dt.clone(),
                    [FacetRestriction {
                        facet: iri("http://www.w3.org/2001/XMLSchema#minInclusive"),
                        value: lit.clone(),
                    }]
                    .into(),
                ),
            ]
            .into(),
        );
        let dr2 = DataRange::ComplementOf(Box::new(DataRange::UnionOf([dr1.clone()].into())));

        let samples = vec![
            a.clone(),
            b.clone(),
            ClassExpression::ObjectIntersectionOf([a.clone(), b.clone()].into()),
            ClassExpression::ObjectUnionOf([a.clone(), b.clone()].into()),
            ClassExpression::ObjectComplementOf(Box::new(a.clone())),
            ClassExpression::ObjectOneOf([Individual::named("urn:t:i0")].into()),
            ClassExpression::ObjectSomeValuesFrom(p.clone(), Box::new(a.clone())),
            ClassExpression::ObjectAllValuesFrom(p.clone(), Box::new(a.clone())),
            ClassExpression::ObjectHasValue(p.clone(), Individual::named("urn:t:i0")),
            ClassExpression::ObjectHasSelf(p.clone()),
            ClassExpression::ObjectMinCardinality(1, p.clone(), Some(Box::new(a.clone()))),
            ClassExpression::ObjectMinCardinality(1, p.clone(), None),
            ClassExpression::ObjectMaxCardinality(2, p.clone(), Some(Box::new(b.clone()))),
            ClassExpression::ObjectExactCardinality(3, p.clone(), None),
            ClassExpression::DataSomeValuesFrom(vec![dp.clone()], dr1.clone()),
            ClassExpression::DataAllValuesFrom(vec![dp.clone()], dr2.clone()),
            ClassExpression::DataHasValue(dp.clone(), lit.clone()),
            ClassExpression::DataMinCardinality(1, dp.clone(), Some(dr1.clone())),
            ClassExpression::DataMaxCardinality(1, dp.clone(), None),
            ClassExpression::DataExactCardinality(1, dp.clone(), Some(dr2.clone())),
        ];

        for (i, x) in samples.iter().enumerate() {
            let mut ok_poll = || Ok::<(), ()>(());
            let mut poller = Poller {
                steps: 0,
                poll: &mut ok_poll,
            };
            let hx = hash_ce_polled(x, &mut poller).unwrap();
            let hx_clone = hash_ce_polled(&x.clone(), &mut poller).unwrap();
            assert_eq!(hx, hx_clone);
            for (j, y) in samples.iter().enumerate() {
                let eq = eq_ce_polled(x, y, &mut poller).unwrap();
                assert_eq!(eq, x == y, "mismatch at ({i}, {j})");
                if eq {
                    let hy = hash_ce_polled(y, &mut poller).unwrap();
                    assert_eq!(hx, hy);
                }
            }
        }

        // Wide ObjectOneOf stops cooperatively during both hash and equality checks.
        let mut wide = BTreeSet::new();
        for i in 0..300usize {
            wide.insert(Individual::anonymous(format!("p{i:03}")));
        }
        let ce1 = ClassExpression::ObjectOneOf(wide.clone());
        let ce2 = ClassExpression::ObjectOneOf(wide);

        let mut polls = 0usize;
        let mut err_after_two = || {
            polls += 1;
            if polls >= 2 { Err("stop") } else { Ok(()) }
        };
        let mut poller = Poller {
            steps: 0,
            poll: &mut err_after_two,
        };
        assert_eq!(hash_ce_polled(&ce1, &mut poller), Err("stop"));

        let mut polls2 = 0usize;
        let mut err_after_two_eq = || {
            polls2 += 1;
            if polls2 >= 2 { Err("stop") } else { Ok(()) }
        };
        let mut poller2 = Poller::<_, _> {
            steps: 0,
            poll: &mut err_after_two_eq,
        };
        assert_eq!(eq_ce_polled(&ce1, &ce2, &mut poller2), Err("stop"));
    }

    #[test]
    fn data_key_single_pass_non_science_below_college_discipline() {
        use crate::classify::{Consistency, Limits, Saturation};
        use crate::ofn_read;

        // Mirrors OWL2Bench DL:
        // - NonScience ≡ ¬Science, NonScience ⊑ CollegeDiscipline, Science ⊑ CollegeDiscipline
        //   => owl:Thing ⊑ CollegeDiscipline
        // - HasKey(:Student () (:hasID)) with EquivalentDataProperties(:hasCode :hasID)
        // - Datatype-value equality ("1"^^xsd:integer == "01"^^xsd:integer) merges :s1 and :s2.
        let src = r#"
            Prefix(:=<http://ex.org/>)
            Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
            Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)
            Ontology(<http://ex.org/test>
                Declaration(Class(:CollegeDiscipline))
                Declaration(Class(:Science))
                Declaration(Class(:NonScience))
                Declaration(Class(:Student))
                Declaration(Class(:Honors))
                Declaration(DataProperty(:hasID))
                Declaration(DataProperty(:hasCode))
                Declaration(NamedIndividual(:s1))
                Declaration(NamedIndividual(:s2))
                EquivalentDataProperties(:hasCode :hasID)
                SubDataPropertyOf(:hasCode owl:topDataProperty)
                SubDataPropertyOf(:hasID owl:topDataProperty)
                HasKey(:Student () (:hasID))
                EquivalentClasses(:NonScience ObjectComplementOf(:Science))
                SubClassOf(:NonScience :CollegeDiscipline)
                SubClassOf(:Science :CollegeDiscipline)
                ClassAssertion(:Student :s1)
                ClassAssertion(:Student :s2)
                ClassAssertion(:Honors :s1)
                DataPropertyAssertion(:hasID :s1 "1"^^xsd:integer)
                DataPropertyAssertion(:hasCode :s2 "01"^^xsd:integer)
            )
        "#;
        let doc = ofn_read::parse(src).unwrap();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let c = sat.classify(&kinds, None, &Limits::default()).unwrap();
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            c.taxonomy.is_subclass(
                &Class::thing(),
                &Class::new("http://ex.org/CollegeDiscipline")
            ),
            "Thing must be subsumed by CollegeDiscipline via NonScience ≡ ¬Science"
        );
        let mut s2_types = BTreeSet::new();
        let _ = sat.visit_realization(&mut |ind, classes| {
            if ind == "http://ex.org/s2" {
                for cl in classes {
                    s2_types.insert(cl.to_owned());
                }
            }
            true
        });
        assert!(
            s2_types.contains("http://ex.org/Honors"),
            "hasCode ≡ hasID with value-equal integer literals must identify s1 and s2"
        );
        assert!(
            s2_types.contains("http://ex.org/CollegeDiscipline"),
            "every named individual must realize CollegeDiscipline"
        );
    }

    #[test]
    fn data_key_exact_cardinality_nominal_and_distinct_fillers() {
        use crate::classify::{Consistency, Limits, Saturation};
        use crate::ofn_read;

        // Mirrors OWL2Bench DL PeopleWithManyHobbies & PGStudent alongside HasKey(Student () (hasID)):
        // - Interest ≡ {i1, i2, i3} with DifferentIndividuals(i1, i2, i3)
        // - PeopleWithManyHobbies ≡ Person ⊓ ≥3 likes.Interest
        // - PGStudent ≡ Student ⊓ =1 enrollFor.PGProgram, FunctionalObjectProperty(enrollFor)
        let src = r#"
            Prefix(:=<http://ex.org/>)
            Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)
            Ontology(<http://ex.org/test>
                Declaration(Class(:Person))
                Declaration(Class(:Student))
                Declaration(Class(:PGStudent))
                Declaration(Class(:PGProgram))
                Declaration(Class(:Interest))
                Declaration(Class(:PeopleWithManyHobbies))
                Declaration(ObjectProperty(:likes))
                Declaration(ObjectProperty(:enrollFor))
                Declaration(DataProperty(:hasID))
                Declaration(DataProperty(:hasCode))
                Declaration(NamedIndividual(:alice))
                Declaration(NamedIndividual(:prog1))
                Declaration(NamedIndividual(:i1))
                Declaration(NamedIndividual(:i2))
                Declaration(NamedIndividual(:i3))
                SubClassOf(:Student :Person)
                FunctionalObjectProperty(:enrollFor)
                EquivalentDataProperties(:hasCode :hasID)
                HasKey(:Student () (:hasID))
                EquivalentClasses(:Interest ObjectOneOf(:i1 :i2 :i3))
                DifferentIndividuals(:i1 :i2 :i3)
                EquivalentClasses(
                    :PeopleWithManyHobbies
                    ObjectIntersectionOf(:Person ObjectMinCardinality(3 :likes :Interest))
                )
                EquivalentClasses(
                    :PGStudent
                    ObjectIntersectionOf(:Student ObjectExactCardinality(1 :enrollFor :PGProgram))
                )
                ClassAssertion(:Student :alice)
                ClassAssertion(:PGProgram :prog1)
                ObjectPropertyAssertion(:enrollFor :alice :prog1)
                ObjectPropertyAssertion(:likes :alice :i1)
                ObjectPropertyAssertion(:likes :alice :i2)
                ObjectPropertyAssertion(:likes :alice :i3)
                DataPropertyAssertion(:hasID :alice "alice-1"^^xsd:string)
            )
        "#;
        let doc = ofn_read::parse(src).unwrap();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let c = sat.classify(&kinds, None, &Limits::default()).unwrap();
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        let mut alice_types = BTreeSet::new();
        let _ = sat.visit_realization(&mut |ind, classes| {
            if ind == "http://ex.org/alice" {
                for cl in classes {
                    alice_types.insert(cl.to_owned());
                }
            }
            true
        });
        assert!(
            alice_types.contains("http://ex.org/PeopleWithManyHobbies"),
            "3 provably distinct nominal fillers must trigger ≥3 likes.Interest: {alice_types:?}"
        );
        assert!(
            alice_types.contains("http://ex.org/PGStudent"),
            "functional enrollFor + filler in PGProgram must trigger =1 enrollFor.PGProgram: {alice_types:?}"
        );
    }

    #[test]
    fn data_key_three_named_fillers_without_distinctness_do_not_trigger_min3() {
        use crate::classify::{Consistency, Limits, Saturation};
        use crate::ofn_read;

        // Negative UNA fixture: i1, i2, i3 are three different individual names WITHOUT
        // DifferentIndividuals, so they can denote fewer than three domain elements and
        // MUST NOT falsely trigger `≥3 likes.Interest`.
        let src = r#"
            Prefix(:=<http://ex.org/>)
            Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)
            Ontology(<http://ex.org/test>
                Declaration(Class(:Person))
                Declaration(Class(:Student))
                Declaration(Class(:Interest))
                Declaration(Class(:PeopleWithManyHobbies))
                Declaration(ObjectProperty(:likes))
                Declaration(DataProperty(:hasID))
                Declaration(DataProperty(:hasCode))
                Declaration(NamedIndividual(:alice))
                Declaration(NamedIndividual(:i1))
                Declaration(NamedIndividual(:i2))
                Declaration(NamedIndividual(:i3))
                SubClassOf(:Student :Person)
                EquivalentDataProperties(:hasCode :hasID)
                HasKey(:Student () (:hasID))
                EquivalentClasses(:Interest ObjectOneOf(:i1 :i2 :i3))
                EquivalentClasses(
                    :PeopleWithManyHobbies
                    ObjectIntersectionOf(:Person ObjectMinCardinality(3 :likes :Interest))
                )
                ClassAssertion(:Student :alice)
                ObjectPropertyAssertion(:likes :alice :i1)
                ObjectPropertyAssertion(:likes :alice :i2)
                ObjectPropertyAssertion(:likes :alice :i3)
                DataPropertyAssertion(:hasID :alice "alice-1"^^xsd:string)
            )
        "#;
        let doc = ofn_read::parse(src).unwrap();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let planned = plan_budgeted_for_data(
            &kinds,
            None,
            None,
            0,
            &mut || Ok::<(), ()>(()),
            &mut |_| true,
            true,
        )
        .unwrap();
        assert!(
            matches!(planned, Plan::Ready(_)),
            "single-pass data-key planner must accept the negative UNA fixture"
        );
        let mut sat = Saturation::new();
        let c = sat.classify(&kinds, None, &Limits::default()).unwrap();
        assert_ne!(c.consistency, Consistency::Inconsistent);
        let mut alice_types = BTreeSet::new();
        let _ = sat.visit_realization(&mut |ind, classes| {
            if ind == "http://ex.org/alice" {
                for cl in classes {
                    alice_types.insert(cl.to_owned());
                }
            }
            true
        });
        assert!(
            !alice_types.contains("http://ex.org/PeopleWithManyHobbies"),
            "three names without DifferentIndividuals must NOT falsely trigger ≥3: {alice_types:?}"
        );
    }

    #[test]
    fn data_key_single_pass_handles_large_axiom_count_past_key_axioms_cap() {
        // Reproduces the owl2bench_dl_u1/u5 failure: > KEY_AXIOMS / 2 axioms with
        // EquivalentDataProperties(:hasCode :hasID) and HasKey(:Student () (:hasID))
        // previously tripped `work > KEY_AXIOMS` after 3 passes; single-pass indexing
        // plans cleanly in one pass.
        let student = Class::new("urn:t:Student");
        let a = Class::new("urn:t:A");
        let b = Class::new("urn:t:B");
        let has_id = DataProperty::new("urn:t:hasID");
        let has_code = DataProperty::new("urn:t:hasCode");
        let other = DataProperty::new("urn:t:other");
        let mut owned: Vec<AxiomKind> = Vec::with_capacity(KEY_AXIOMS + 16);
        owned.push(AxiomKind::EquivalentDataProperties(
            [has_id.clone(), has_code.clone()].into(),
        ));
        owned.push(AxiomKind::HasKey(
            ClassExpression::Class(student.clone()),
            BTreeSet::new(),
            [has_id.clone()].into(),
        ));
        owned.push(AxiomKind::SubClassOf(
            ClassExpression::Class(student.clone()),
            ClassExpression::ObjectUnionOf(
                [
                    ClassExpression::Class(a.clone()),
                    ClassExpression::Class(b.clone()),
                ]
                .into(),
            ),
        ));
        let s1 = Individual::named("urn:t:s1");
        let s2 = Individual::named("urn:t:s2");
        owned.push(AxiomKind::ClassAssertion(
            ClassExpression::Class(student.clone()),
            s1.clone(),
        ));
        owned.push(AxiomKind::ClassAssertion(
            ClassExpression::Class(student),
            s2.clone(),
        ));
        owned.push(AxiomKind::DataPropertyAssertion(
            has_id,
            s1.clone(),
            Literal::simple("id-1"),
        ));
        owned.push(AxiomKind::DataPropertyAssertion(
            has_code,
            s2,
            Literal::simple("id-2"),
        ));
        // Pad past KEY_AXIOMS with unrelated non-key data assertions.
        let pad_lit = Literal::simple("pad");
        for _ in 0..=KEY_AXIOMS {
            owned.push(AxiomKind::DataPropertyAssertion(
                other.clone(),
                s1.clone(),
                pad_lit.clone(),
            ));
        }
        let refs: Vec<&AxiomKind> = owned.iter().collect();
        let planned = plan_budgeted_for_data(
            &refs,
            None,
            None,
            0,
            &mut || Ok::<(), ()>(()),
            &mut |_| true,
            true,
        )
        .unwrap();
        assert!(
            matches!(planned, Plan::Ready(_)),
            "single-pass key column planner must succeed past KEY_AXIOMS input axioms"
        );
    }

    #[test]
    fn data_key_equivalent_clique_uses_linear_scc_sharing_and_bounds_dag() {
        // 1. Large equivalent-property clique (5,000 equivalent data properties in one
        //    HasKey list): SCC collapsing must share a single column in O(N) memory
        //    rather than materializing O(N^2) = 25M reachability pairs.
        let n = 5_000usize;
        let props: Vec<DataProperty> = (0..n)
            .map(|i| DataProperty::new(format!("urn:t:eq_{i}")))
            .collect();
        let student = Class::new("urn:t:Student");
        let a = Class::new("urn:t:A");
        let b = Class::new("urn:t:B");
        let s1 = Individual::named("urn:t:s1");
        let s2 = Individual::named("urn:t:s2");
        let eq_set: BTreeSet<DataProperty> = props.iter().cloned().collect();
        let owned = [
            AxiomKind::EquivalentDataProperties(eq_set.clone()),
            AxiomKind::HasKey(
                ClassExpression::Class(student.clone()),
                BTreeSet::new(),
                eq_set,
            ),
            AxiomKind::SubClassOf(
                ClassExpression::Class(student.clone()),
                ClassExpression::ObjectUnionOf(
                    [ClassExpression::Class(a), ClassExpression::Class(b)].into(),
                ),
            ),
            AxiomKind::ClassAssertion(ClassExpression::Class(student.clone()), s1.clone()),
            AxiomKind::ClassAssertion(ClassExpression::Class(student), s2.clone()),
            AxiomKind::DataPropertyAssertion(props[0].clone(), s1, Literal::simple("v1")),
            AxiomKind::DataPropertyAssertion(props[n - 1].clone(), s2, Literal::simple("v2")),
        ];
        let refs: Vec<&AxiomKind> = owned.iter().collect();

        // Directly verify SCC collapse in `build_key_targets`: 5,000 properties -> 1 SCC, 1 pair.
        let mut peak = 0usize;
        let mut admit = |bytes: usize| {
            peak = peak.max(bytes);
            true
        };
        let mut poll_ok = || Ok::<(), ()>(());
        let mut poller = Poller::<(), _, true> {
            steps: 0,
            poll: &mut poll_ok,
        };
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut admit,
        };
        let mut key_props: BTreeSet<&DataProperty> = BTreeSet::new();
        for &k in &refs {
            assert!(collect_key_data_props(k, &mut key_props, &mut budget, &mut poller).unwrap());
        }
        let sub_edges = build_key_sub_edges(&refs, &mut budget, &mut poller)
            .unwrap()
            .expect("linear sub_edges");
        let targets = build_key_targets(&key_props, &sub_edges, &mut budget, &mut poller)
            .unwrap()
            .expect("O(N) SCC targets");
        assert_eq!(
            targets.num_key_cols, 1,
            "entire clique shares 1 key SCC column"
        );
        assert_eq!(targets.scc_cols.len(), 1);
        assert_eq!(targets.scc_cols[0].len(), 1);
        drop(targets);
        drop(sub_edges);
        // Linear memory: well under 4 MiB for 5,000 properties (naive O(N^2) would exceed 200 MiB).
        assert!(
            peak < 4 * 1024 * 1024,
            "SCC sharing must keep peak memory linear in N, got {peak} bytes"
        );

        // Full planner must also succeed cleanly under a modest 4 MiB memory cap.
        let planned = plan_budgeted_for_data(
            &refs,
            Some(4 * 1024 * 1024),
            None,
            0,
            &mut || Ok::<(), ()>(()),
            &mut |_| true,
            true,
        )
        .unwrap();
        assert!(
            matches!(planned, Plan::Ready(_)),
            "5,000-property equivalent data-key clique must plan under 4 MiB cap"
        );

        // 2. Acyclic chain of 1,500 distinct key properties (1,500 * 1,501 / 2 = 1.125M pairs >
        //    KEY_REACH_PAIRS_CAP = 524,288) must be cleanly declined by the reachability cap.
        let m = 1_500usize;
        let chain_props: Vec<DataProperty> = (0..m)
            .map(|i| DataProperty::new(format!("urn:t:ch_{i}")))
            .collect();
        let mut chain_axioms = Vec::with_capacity(m + 2);
        for i in 0..m - 1 {
            chain_axioms.push(AxiomKind::SubDataPropertyOf(
                chain_props[i].clone(),
                chain_props[i + 1].clone(),
            ));
        }
        let chain_refs: Vec<&AxiomKind> = chain_axioms.iter().collect();
        let key_set: BTreeSet<&DataProperty> = chain_props.iter().collect();
        let mut admit2 = |_: usize| true;
        let mut poll_ok2 = || Ok::<(), ()>(());
        let mut poller2 = Poller::<(), _, true> {
            steps: 0,
            poll: &mut poll_ok2,
        };
        let mut budget2 = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut admit2,
        };
        let sub_edges2 = build_key_sub_edges(&chain_refs, &mut budget2, &mut poller2)
            .unwrap()
            .expect("linear chain edges");
        let capped = build_key_targets(&key_set, &sub_edges2, &mut budget2, &mut poller2).unwrap();
        assert!(
            capped.is_none(),
            "quadratic acyclic reachability must hit KEY_REACH_PAIRS_CAP cleanly"
        );
    }

    #[test]
    fn object_only_has_key_skips_data_subproperty_graph() {
        // Object-only HasKey alongside 4,000 unrelated SubDataPropertyOf axioms must not
        // construct or charge a reverse data-property graph.
        let c = Class::new("urn:t:C");
        let a = Class::new("urn:t:A");
        let b = Class::new("urn:t:B");
        let op = ObjectPropertyExpression::Property(ObjectProperty::new("urn:t:op"));
        let i1 = Individual::named("urn:t:i1");
        let i2 = Individual::named("urn:t:i2");
        let mut owned: Vec<AxiomKind> = Vec::with_capacity(4_010);
        owned.push(AxiomKind::HasKey(
            ClassExpression::Class(c.clone()),
            [op].into(),
            BTreeSet::new(),
        ));
        owned.push(AxiomKind::SubClassOf(
            ClassExpression::Class(c.clone()),
            ClassExpression::ObjectUnionOf(
                [ClassExpression::Class(a), ClassExpression::Class(b)].into(),
            ),
        ));
        owned.push(AxiomKind::ClassAssertion(
            ClassExpression::Class(c.clone()),
            i1.clone(),
        ));
        owned.push(AxiomKind::ClassAssertion(ClassExpression::Class(c), i2));
        for k in 0..4_000usize {
            let sub = DataProperty::new(format!("urn:t:d_{k}"));
            let sup = DataProperty::new(format!("urn:t:d_{}", k + 1));
            owned.push(AxiomKind::SubDataPropertyOf(sub, sup));
        }
        // Include one unrelated data assertion so `data == Some(true)` is active.
        owned.push(AxiomKind::DataPropertyAssertion(
            DataProperty::new("urn:t:d_0"),
            i1,
            Literal::simple("x"),
        ));
        let refs: Vec<&AxiomKind> = owned.iter().collect();

        // Building `sub_edges` for 4,000 SubDataPropertyOf axioms would require > 250 KiB;
        // skipping it keeps peak planner scratch well below 64 KiB.
        let mut peak = 0usize;
        let planned = plan_budgeted_for_data(
            &refs,
            Some(256 * 1024),
            None,
            0,
            &mut || Ok::<(), ()>(()),
            &mut |bytes| {
                peak = peak.max(bytes);
                bytes <= 64 * 1024
            },
            true,
        )
        .unwrap();
        assert!(
            matches!(planned, Plan::Ready(_)),
            "object-only HasKey must skip building the reverse data-property graph (peak={peak})"
        );
    }

    #[test]
    fn data_key_duplicate_fanout_deduplicated_and_bounded() {
        // 1. A subproperty reaching 512 distinct key columns with 10,000 duplicate
        //    `DataHasValue` occurrences has 5,120,000 raw `(value, col)` pairs (>
        //    KEY_VALUE_DIST_WORK_CAP = 2,097,152), but per-SCC deduplication collapses
        //    it to 1 staged value fanned out once across 512 columns.
        let n_cols = 512usize;
        let sub = DataProperty::new("urn:t:sub");
        let key_props_owned: Vec<DataProperty> = (0..n_cols)
            .map(|i| DataProperty::new(format!("urn:t:k_{i}")))
            .collect();
        let a = Class::new("urn:t:A");
        let mut owned: Vec<AxiomKind> = Vec::with_capacity(n_cols + 10_000);
        for k in &key_props_owned {
            owned.push(AxiomKind::SubDataPropertyOf(sub.clone(), k.clone()));
        }
        let dup_lit = Literal::simple("dup");
        for _ in 0..10_000usize {
            owned.push(AxiomKind::SubClassOf(
                ClassExpression::Class(a.clone()),
                ClassExpression::DataHasValue(sub.clone(), dup_lit.clone()),
            ));
        }
        let refs: Vec<&AxiomKind> = owned.iter().collect();
        let key_set: BTreeSet<&DataProperty> = key_props_owned.iter().collect();

        let mut admit = |_: usize| true;
        let mut poll_ok = || Ok::<(), ()>(());
        let mut poller = Poller::<(), _, true> {
            steps: 0,
            poll: &mut poll_ok,
        };
        let mut budget = PlanBudget {
            live_base: 0,
            held: 0,
            admit: &mut admit,
        };
        let sub_edges = build_key_sub_edges(&refs, &mut budget, &mut poller)
            .unwrap()
            .expect("sub_edges");
        let targets = build_key_targets(&key_set, &sub_edges, &mut budget, &mut poller)
            .unwrap()
            .expect("targets");
        let cols = build_key_columns(&targets, &key_set, &refs, None, &mut budget, &mut poller)
            .unwrap()
            .expect("deduplicated duplicate fanout must succeed under KEY_VALUE_DIST_WORK_CAP");
        assert_eq!(cols.cols.len(), n_cols);
        for k in &key_props_owned {
            assert_eq!(cols.get(k).len(), 1);
            assert!(cols.get(k).values().next().unwrap().unrestricted);
        }

        // 2. Same 512 key columns with 5,000 distinct values (`512 * 5,000 = 2,560,000 >
        //    KEY_VALUE_DIST_WORK_CAP`) must cleanly decline at the work cap.
        let mut distinct_owned: Vec<AxiomKind> = Vec::with_capacity(n_cols + 5_000);
        for k in &key_props_owned {
            distinct_owned.push(AxiomKind::SubDataPropertyOf(sub.clone(), k.clone()));
        }
        for i in 0..5_000usize {
            distinct_owned.push(AxiomKind::SubClassOf(
                ClassExpression::Class(a.clone()),
                ClassExpression::DataHasValue(sub.clone(), Literal::simple(format!("v_{i}"))),
            ));
        }
        let distinct_refs: Vec<&AxiomKind> = distinct_owned.iter().collect();
        let capped = build_key_columns(
            &targets,
            &key_set,
            &distinct_refs,
            None,
            &mut budget,
            &mut poller,
        )
        .unwrap();
        assert!(
            capped.is_none(),
            "distinct fanout exceeding KEY_VALUE_DIST_WORK_CAP must decline cleanly"
        );
    }
}
