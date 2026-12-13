//! Sound DL-safe SWRL rule evaluation for OWL 2 DL classification (roadmap items 970 & 971).
//!
//! Under OWL 2 DL-safe semantics (Motik, Sattler & Studer, *Query Answering for OWL-DL with
//! Rules*, JWS 2005), every individual variable in a `DLSafeRule` ranges strictly over the
//! finite set of named individuals explicitly occurring in the ontology; anonymous
//! individuals and existential witnesses never trigger a DL-safe rule.
//!
//! Evaluation proceeds in four sound stages over a memory- and work-metered session:
//!
//! 1. **Lower bound without rules (`L_0`).** Classify the OWL axioms alone. If `L_0` is
//!    inconsistent, monotonicity proves the full ontology inconsistent immediately, even if
//!    some rules contain unsupported built-ins.
//! 2. **Fast rolled-up upper bound (`U_rollup`).** When all rules are supported and every
//!    rule rolls up into stronger tree-shaped OWL 2 `SubClassOf` axioms (dropping cyclic or
//!    extra body atoms, which strictly strengthens each rule), classify `O_owl ∪ U_rollup`.
//!    If `U_rollup` is consistent, complete and agrees with `L_0` on every named-class
//!    subsumption and every named individual type, the sandwich `L_0 ⊆ O ⊆ U_rollup`
//!    certifies the answer immediately.
//! 3. **Sound forward-chaining fixpoint (`L_0 → L_1 → … → L_k`).** Evaluate supported
//!    DL-safe rules over entailed ABox facts (entailed class types, `SameIndividual`
//!    equivalences, `DifferentIndividuals` including disjoint entailed classes, property
//!    hierarchy/inverses/transitivity/chains/reflexivity, data assertions, `DataRangeAtom`
//!    and `swrlb:*` built-ins) to derive entailed ground assertions and re-classify until
//!    fixpoint or inconsistency. An inconsistent lower bound certifies the ontology
//!    inconsistent even when other rules use unsupported built-ins.
//! 4. **Exact DL-safe OWL 2 DL grounding.** When all rules are supported and the lower bound
//!    is consistent, first re-check the rolled-up upper bound (unguarded and nominal-guarded)
//!    against the fixpoint `L_k`. If the bounds still differ, soundly prune candidate named
//!    individuals per variable via disjointness and encode each surviving ground rule
//!    `(a_1 ∈ B_1) ∧ … ∧ (a_m ∈ B_m) → (h ∈ H)` into an exact, conservative OWL 2 DL axiom
//!    using a fresh auxiliary object property `aux` with `ObjectPropertyAssertion(aux, h, a_i)`
//!    and `SubClassOf(ObjectIntersectionOf({h}, ∃aux.({a_1} ⊓ B_1), …), H)`. That encoding
//!    captures disjunctive case splits, contraposition, `SameIndividual` merges and nominal
//!    unsatisfiability with zero fresh classes or individuals.
//!
//! Any rule that is not DL-safe, uses an unsupported built-in (when the lower bound stays
//! consistent), or exceeds the grounding or work budget causes the module to decline cleanly
//! (`Ok(None)`), leaving the rule excluded rather than silently dropped.

use super::certified::{Session, admit, sort};
use super::dtcheck::range::{
    Defs, Fail as DtFail, MembershipDefs, RangeBuild, RangeCheck, Ranges, Rid, map_backing_bytes,
};
use super::dtcheck::value::{self as dtval, DVal};
use super::*;
use crate::transform::Meter;
use AxiomKind as K;
use ClassExpression as C;
use DataRange as R;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, Zero};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Maximum work units spent scanning, joining, and comparing within one call.
const SWRL_WORK_BUDGET: usize = 1 << 24;
/// Maximum forward-chaining iterations before handing off to exact grounding / bounds.
const MAX_FC_ROUNDS: usize = 32;
/// Maximum ground assertions emitted by forward chaining across all rounds.
const MAX_FC_DERIVED: usize = 8_192;
/// Maximum exact grounded OWL clauses emitted in Stage 4.
const MAX_GROUND_CLAUSES: usize = 8_192;
/// Base IRI for the fresh auxiliary linking property used in exact grounding.
/// Kept distinct from `dl_reduce::PREFIX` (`urn:sparkles:internal:`) so Stage 4b
/// grounded ontologies remain eligible for `dl_reduce`, projection, and locality.
const AUX_LINK_BASE: &str = "urn:sparkles:swrl-aux-link:";
/// Base IRI for the fresh named-individual guard property used to encode DL-safe
/// path-shaped SWRL rules as property chains (`G ∘ p_1 ∘ G ∘ … ∘ G ∘ p_k ∘ G ⊑ head`).
/// Kept distinct from `dl_reduce::PREFIX` so encoded ontologies remain eligible for
/// `dl_reduce`, projection, and locality.
const NAMED_GUARD_BASE: &str = "urn:sparkles:swrl-named-guard:";

struct Scratch<'a> {
    meter: &'a Meter<'a>,
    limits: &'a Limits,
    work: Cell<usize>,
}

#[derive(Debug)]
enum WorkStop {
    Declined,
    Error(Error),
}

impl From<Error> for WorkStop {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}

fn work_result<T>(result: Result<T, WorkStop>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(WorkStop::Declined) => Ok(None),
        Err(WorkStop::Error(error)) => Err(error),
    }
}

impl Scratch<'_> {
    fn charge(&self, n: usize) -> usize {
        let now = self.work.get().saturating_add(n);
        self.work.set(now);
        now
    }

    fn spend(&self, n: usize) -> Result<bool, Error> {
        let before = self.work.get();
        let now = self.charge(n);
        if before / RANGE_POLL_STEP != now / RANGE_POLL_STEP {
            poll(self.limits)?;
        }
        Ok(now <= SWRL_WORK_BUDGET)
    }

    fn tick(&self, units: usize) -> Result<(), WorkStop> {
        if self.spend(units)? {
            Ok(())
        } else {
            Err(WorkStop::Declined)
        }
    }

    fn admit_copy(
        &self,
        held: &mut Held<'_>,
        prepaid: &mut usize,
        bytes: usize,
    ) -> Result<(), WorkStop> {
        if bytes == 0 {
            poll(self.limits)?;
        }
        self.tick(1)?;
        let covered = bytes.min(*prepaid);
        *prepaid -= covered;
        held.grow(bytes - covered, self.limits)
            .map_err(WorkStop::from)
    }

    fn copy_class(&self, class: &C, held: &mut Held<'_>) -> Result<C, WorkStop> {
        let mut prepaid = dl_reduce::ce_retained_bytes_poll(class, &mut |n| self.tick(n))?;
        held.grow(prepaid, self.limits)?;
        copy::copy_class_checked(class, |bytes| self.admit_copy(held, &mut prepaid, bytes))
    }

    fn copy_range(&self, range: &R, held: &mut Held<'_>) -> Result<R, WorkStop> {
        let mut prepaid = dl_reduce::dr_retained_bytes_poll(range, &mut |n| self.tick(n))?;
        held.grow(prepaid, self.limits)?;
        copy::copy_range_checked(range, |bytes| self.admit_copy(held, &mut prepaid, bytes))
    }

    fn grow(&self, bytes: usize) -> Result<(), Error> {
        admit(self.meter.grow(bytes), self.limits)
    }

    fn push<T>(&self, v: &mut Vec<T>, x: T) -> Result<(), Error> {
        admit(self.meter.push(v, x), self.limits)
    }
}

struct Held<'m> {
    meter: &'m Meter<'m>,
    bytes: usize,
}

impl<'m> Held<'m> {
    fn new(meter: &'m Meter<'m>) -> Self {
        Self { meter, bytes: 0 }
    }

    fn grow(&mut self, bytes: usize, limits: &Limits) -> Result<(), Error> {
        if bytes == 0 {
            return Ok(());
        }
        admit(self.meter.grow(bytes), limits)?;
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(())
    }

    fn push<T>(&mut self, v: &mut Vec<T>, x: T, limits: &Limits) -> Result<(), Error> {
        let before = vec_bytes(v);
        admit(self.meter.push(v, x), limits)?;
        let after = vec_bytes(v);
        self.bytes = self.bytes.saturating_add(after.saturating_sub(before));
        Ok(())
    }

    fn insert_map_with<K: Eq + std::hash::Hash, V>(
        &mut self,
        m: &mut FxHashMap<K, V>,
        extra_bytes: usize,
        limits: &Limits,
        make: impl FnOnce() -> (K, V),
    ) -> Result<(), Error> {
        let entry_size = size_of::<(K, V)>();
        let old_table = super::dl_clause::hash_table_bytes(m.capacity(), entry_size);
        let table_grow =
            super::dl_clause::hash_table_grow_bound(m.len(), m.capacity(), 1, entry_size).ok_or(
                Error::Memory {
                    used: usize::MAX,
                    limit: limits.max_memory.unwrap_or(usize::MAX),
                },
            )?;
        let add = table_grow.checked_add(extra_bytes).ok_or(Error::Memory {
            used: usize::MAX,
            limit: limits.max_memory.unwrap_or(usize::MAX),
        })?;
        self.grow(add, limits)?;
        let (k, v) = make();
        m.insert(k, v);
        let new_table = super::dl_clause::hash_table_bytes(m.capacity(), entry_size);
        let kept_table = new_table.saturating_sub(old_table);
        let release = table_grow.saturating_sub(kept_table);
        if release > 0 {
            self.trim_to(self.bytes.saturating_sub(release));
        }
        Ok(())
    }

    fn insert_set_with<K: Eq + std::hash::Hash>(
        &mut self,
        set: &mut FxHashSet<K>,
        extra_bytes: usize,
        limits: &Limits,
        make: impl FnOnce() -> K,
    ) -> Result<(), Error> {
        let entry_size = size_of::<K>();
        let old_table = super::dl_clause::hash_table_bytes(set.capacity(), entry_size);
        let table_grow =
            super::dl_clause::hash_table_grow_bound(set.len(), set.capacity(), 1, entry_size)
                .ok_or(Error::Memory {
                    used: usize::MAX,
                    limit: limits.max_memory.unwrap_or(usize::MAX),
                })?;
        let add = table_grow.checked_add(extra_bytes).ok_or(Error::Memory {
            used: usize::MAX,
            limit: limits.max_memory.unwrap_or(usize::MAX),
        })?;
        self.grow(add, limits)?;
        set.insert(make());
        let new_table = super::dl_clause::hash_table_bytes(set.capacity(), entry_size);
        let kept_table = new_table.saturating_sub(old_table);
        let release = table_grow.saturating_sub(kept_table);
        if release > 0 {
            self.trim_to(self.bytes.saturating_sub(release));
        }
        Ok(())
    }

    fn push_with<T>(
        &mut self,
        v: &mut Vec<T>,
        extra_bytes: usize,
        limits: &Limits,
        make: impl FnOnce() -> T,
    ) -> Result<(), Error> {
        let grow = super::dl_clause::vec_grow_bound(v).ok_or(Error::Memory {
            used: usize::MAX,
            limit: limits.max_memory.unwrap_or(usize::MAX),
        })?;
        let peak = grow.checked_add(extra_bytes).ok_or(Error::Memory {
            used: usize::MAX,
            limit: limits.max_memory.unwrap_or(usize::MAX),
        })?;
        self.grow(peak, limits)?;
        let before = vec_bytes(v);
        v.push(make());
        let after = vec_bytes(v);
        let kept_vec = after.saturating_sub(before);
        let release = grow.saturating_sub(kept_vec);
        if release > 0 {
            self.trim_to(self.bytes.saturating_sub(release));
        }
        Ok(())
    }

    fn insert_tree<T: Ord>(
        &mut self,
        set: &mut BTreeSet<T>,
        value: T,
        limits: &Limits,
    ) -> Result<bool, Error> {
        if set.contains(&value) {
            return Ok(false);
        }
        self.grow(
            dl_reduce::btree_set_bytes::<T>(set.len() + 1)
                - dl_reduce::btree_set_bytes::<T>(set.len()),
            limits,
        )?;
        Ok(set.insert(value))
    }

    fn take_from(&mut self, source: &mut Self, bytes: usize) {
        debug_assert!(std::ptr::eq(self.meter, source.meter));
        source.bytes -= bytes;
        self.bytes += bytes;
    }

    fn trim_to(&mut self, bytes: usize) {
        debug_assert!(bytes <= self.bytes);
        self.meter.free(self.bytes.saturating_sub(bytes));
        self.bytes = bytes;
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.meter.free(self.bytes);
    }
}

struct Live<'m> {
    sat: Saturation,
    held: Held<'m>,
}

type Ran<'m> = (Live<'m>, bool, Option<Taxonomy>, Stats, usize);

fn thing() -> C {
    C::Class(Class::thing())
}

fn nothing() -> C {
    C::Class(Class::nothing())
}

fn singleton_heap(ind: &NamedIndividual) -> usize {
    dl_reduce::btree_set_bytes::<Individual>(1).saturating_add(ind.as_str().len())
}

fn singleton(ind: &NamedIndividual) -> C {
    let mut set = BTreeSet::new();
    set.insert(Individual::Named(ind.clone()));
    C::ObjectOneOf(set)
}

// The backing set grows while operands are live. Check comparisons as well
// as insertion counts, since two nested operands can share a long prefix.
fn insert_intersection_part<T: polled::CopySetKey>(
    flat: &mut BTreeSet<T>,
    part: T,
    steps: &mut usize,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<(), WorkStop> {
    s.tick(1)?;
    let len = flat.len();
    let before = held.bytes;
    held.grow(
        dl_reduce::btree_set_bytes::<T>(len + 1) - dl_reduce::btree_set_bytes::<T>(len),
        s.limits,
    )?;
    polled::insert_checked(flat, part, steps, || {
        poll(s.limits)?;
        s.tick(1)
    })?;
    if flat.len() == len {
        held.trim_to(before);
    }
    Ok(())
}

fn intersect_ces(parts: Vec<C>, held: &mut Held<'_>, s: &Scratch<'_>) -> Result<C, WorkStop> {
    let mut flat = BTreeSet::new();
    let mut steps = 0;
    for p in parts {
        s.tick(1)?;
        match p {
            C::Class(c) if c.as_str() == crate::vocab::OWL_THING => {}
            C::ObjectIntersectionOf(cs) => {
                for member in cs {
                    insert_intersection_part(&mut flat, member, &mut steps, held, s)?;
                }
            }
            other => insert_intersection_part(&mut flat, other, &mut steps, held, s)?,
        }
    }
    Ok(match flat.len() {
        0 => {
            held.grow(crate::vocab::OWL_THING.len(), s.limits)?;
            thing()
        }
        1 => {
            let member = flat.into_iter().next().expect("len 1");
            held.trim_to(held.bytes - dl_reduce::btree_set_bytes::<C>(1));
            member
        }
        _ => C::ObjectIntersectionOf(flat),
    })
}

fn intersect_drs<'a>(
    parts: impl IntoIterator<Item = Cow<'a, R>>,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<R, WorkStop> {
    let mut flat = BTreeSet::new();
    let mut steps = 0;
    let mut insert = |member: Cow<'_, R>| {
        let before = held.bytes;
        let len = flat.len();
        let member = match member {
            Cow::Borrowed(range) => s.copy_range(range, held)?,
            Cow::Owned(range) => range,
        };
        insert_intersection_part(&mut flat, member, &mut steps, held, s)?;
        if flat.len() == len {
            held.trim_to(before);
        }
        Ok::<(), WorkStop>(())
    };
    for p in parts {
        s.tick(1)?;
        if matches!(p.as_ref(), R::Datatype(d) if d.as_str() == crate::vocab::RDFS_LITERAL) {
            continue;
        }
        match p {
            Cow::Borrowed(R::IntersectionOf(rs)) => {
                for member in rs {
                    insert(Cow::Borrowed(member))?;
                }
            }
            Cow::Owned(R::IntersectionOf(rs)) => {
                for member in rs {
                    insert(Cow::Owned(member))?;
                }
            }
            other => insert(other)?,
        }
    }
    Ok(match flat.len() {
        0 => {
            held.grow(crate::vocab::RDFS_LITERAL.len(), s.limits)?;
            R::Datatype(Datatype::literal())
        }
        1 => {
            let member = flat.into_iter().next().expect("len 1");
            held.trim_to(held.bytes - dl_reduce::btree_set_bytes::<R>(1));
            member
        }
        _ => R::IntersectionOf(flat),
    })
}

fn same_taxonomy(a: &Taxonomy, b: &Taxonomy, s: &Scratch<'_>) -> Result<Option<bool>, Error> {
    let (na, nb) = (a.nodes(), b.nodes());
    if na.len() != nb.len() {
        return Ok(Some(false));
    }
    let mut pa: Vec<usize> = Vec::new();
    let mut pb: Vec<usize> = Vec::new();
    for (x, y) in na.iter().zip(nb) {
        if !s.spend(1 + x.classes.len() + x.parents.len())? {
            return Ok(None);
        }
        if x.classes != y.classes || x.parents.len() != y.parents.len() {
            return Ok(Some(false));
        }
        if x.parents != y.parents {
            pa.clear();
            pb.clear();
            for &p in &x.parents {
                s.push(&mut pa, p)?;
            }
            for &p in &y.parents {
                s.push(&mut pb, p)?;
            }
            pa.sort_unstable();
            pb.sort_unstable();
            if pa != pb {
                return Ok(Some(false));
            }
        }
    }
    s.meter.free(vec_bytes(&pa) + vec_bytes(&pb));
    Ok(Some(true))
}

fn named_types(
    sat: &Saturation,
    tax: &Taxonomy,
    names: &[NamedIndividual],
    s: &Scratch<'_>,
) -> Result<Option<Vec<u64>>, Error> {
    let mut pairs = Vec::new();
    let mut failed: Option<Error> = None;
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

// ------------------------------------------------------------------ built-ins & datatypes ------

mod builtins {
    use super::*;

    const SWRLB: &str = crate::vocab::SWRLB;
    /// Maximum bit length for exact integer/decimal arithmetic results before declining (`Unknown`).
    const MAX_NUM_BITS: usize = 16_384;
    /// Maximum fractional decimal scale for exact decimal arithmetic results.
    const MAX_DEC_SCALE: u32 = 4_096;

    pub(super) fn is_supported(iri: &str, arity: usize) -> bool {
        let Some(local) = iri.strip_prefix(SWRLB) else {
            return false;
        };
        match local {
            "equal"
            | "notEqual"
            | "lessThan"
            | "lessThanOrEqual"
            | "greaterThan"
            | "greaterThanOrEqual"
            | "unaryPlus"
            | "unaryMinus"
            | "abs"
            | "ceiling"
            | "floor"
            | "round"
            | "stringEqualIgnoreCase"
            | "stringLength"
            | "upperCase"
            | "lowerCase"
            | "normalizeSpace"
            | "contains"
            | "containsIgnoreCase"
            | "startsWith"
            | "endsWith"
            | "booleanNot" => arity == 2,
            "subtract" | "divide" | "integerDivide" | "mod" => arity == 3,
            "add" | "multiply" => arity >= 3,
            "stringConcat" => arity >= 2,
            "substring" => arity == 3 || arity == 4,
            _ => false,
        }
    }

    pub(super) fn binds_first(iri: &str) -> bool {
        matches!(
            iri.strip_prefix(SWRLB),
            Some(
                "add"
                    | "multiply"
                    | "subtract"
                    | "divide"
                    | "integerDivide"
                    | "mod"
                    | "unaryPlus"
                    | "unaryMinus"
                    | "abs"
                    | "ceiling"
                    | "floor"
                    | "round"
                    | "stringConcat"
                    | "stringLength"
                    | "upperCase"
                    | "lowerCase"
                    | "normalizeSpace"
                    | "substring"
                    | "booleanNot"
            )
        )
    }

    /// Exact finite decimal `mantissa * 10^(-scale)` in canonical reduced form.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct Decimal {
        mantissa: BigInt,
        scale: u32,
    }

    impl Decimal {
        fn from_int(n: BigInt) -> Self {
            Self {
                mantissa: n,
                scale: 0,
            }
        }

        fn normalized(mut mantissa: BigInt, mut scale: u32) -> Self {
            if mantissa.is_zero() {
                return Self { mantissa, scale: 0 };
            }
            let ten = BigInt::from(10u32);
            while scale > 0 {
                let (q, r) = mantissa.div_rem(&ten);
                if r.is_zero() {
                    mantissa = q;
                    scale -= 1;
                } else {
                    break;
                }
            }
            Self { mantissa, scale }
        }

        fn parse(lex: &str) -> Option<Self> {
            if lex.len() > dtval::MAX_DIGITS {
                return None;
            }
            let (neg, body) = match lex.as_bytes().first() {
                Some(b'-') => (true, &lex[1..]),
                Some(b'+') => (false, &lex[1..]),
                _ => (false, lex),
            };
            let (int_part, frac_part) = body.split_once('.').unwrap_or((body, ""));
            let frac_trimmed = frac_part.trim_end_matches('0');
            let mut digits = String::with_capacity(int_part.len() + frac_trimmed.len() + 1);
            if int_part.is_empty() && frac_trimmed.is_empty() {
                digits.push('0');
            } else {
                digits.push_str(int_part);
                digits.push_str(frac_trimmed);
            }
            let mut mantissa = BigInt::parse_bytes(digits.as_bytes(), 10)?;
            if neg {
                mantissa = -mantissa;
            }
            let scale = u32::try_from(frac_trimmed.len()).ok()?;
            Some(Self::normalized(mantissa, scale))
        }

        fn fits(&self) -> bool {
            self.scale <= MAX_DEC_SCALE && (self.mantissa.bits() as usize) <= MAX_NUM_BITS
        }

        fn align(&self, other: &Self) -> Option<(BigInt, BigInt, u32)> {
            let scale = self.scale.max(other.scale);
            if scale > MAX_DEC_SCALE {
                return None;
            }
            let extra_a = scale - self.scale;
            let extra_b = scale - other.scale;
            // ~3.33 bits per decimal digit; reject before allocating huge powers of 10.
            if (self.mantissa.bits() as usize).saturating_add((extra_a as usize) * 4) > MAX_NUM_BITS
                || (other.mantissa.bits() as usize).saturating_add((extra_b as usize) * 4)
                    > MAX_NUM_BITS
            {
                return None;
            }
            let ten = BigInt::from(10u32);
            let a = if extra_a == 0 {
                self.mantissa.clone()
            } else {
                &self.mantissa * ten.pow(extra_a)
            };
            let b = if extra_b == 0 {
                other.mantissa.clone()
            } else {
                &other.mantissa * ten.pow(extra_b)
            };
            Some((a, b, scale))
        }

        fn add(&self, other: &Self) -> Option<Self> {
            let (a, b, scale) = self.align(other)?;
            let out = Self::normalized(a + b, scale);
            out.fits().then_some(out)
        }

        fn sub(&self, other: &Self) -> Option<Self> {
            let (a, b, scale) = self.align(other)?;
            let out = Self::normalized(a - b, scale);
            out.fits().then_some(out)
        }

        fn mul(&self, other: &Self) -> Option<Self> {
            let scale = self.scale.checked_add(other.scale)?;
            if scale > MAX_DEC_SCALE
                || (self.mantissa.bits() as usize).saturating_add(other.mantissa.bits() as usize)
                    > MAX_NUM_BITS
            {
                return None;
            }
            let out = Self::normalized(&self.mantissa * &other.mantissa, scale);
            out.fits().then_some(out)
        }

        /// Returns `Err(())` on division by zero, `Ok(None)` when the exact decimal expansion
        /// is non-terminating or exceeds precision limits.
        fn div(&self, other: &Self) -> Result<Option<Self>, ()> {
            if other.mantissa.is_zero() {
                return Err(());
            }
            let Some((mut num, mut den, _)) = self.align(other) else {
                return Ok(None);
            };
            if den.is_negative() {
                num = -num;
                den = -den;
            }
            let g = num.gcd(&den);
            num /= &g;
            den /= &g;
            let two = BigInt::from(2u32);
            let five = BigInt::from(5u32);
            let mut twos = 0u32;
            while (&den % &two).is_zero() {
                den /= &two;
                twos = twos.saturating_add(1);
                if twos > MAX_DEC_SCALE {
                    return Ok(None);
                }
            }
            let mut fives = 0u32;
            while (&den % &five).is_zero() {
                den /= &five;
                fives = fives.saturating_add(1);
                if fives > MAX_DEC_SCALE {
                    return Ok(None);
                }
            }
            if !den.is_one() {
                // Non-terminating decimal fraction (e.g. 1/3): XPath decimal precision is
                // implementation-defined, so decline soundly rather than guessing a rounding.
                return Ok(None);
            }
            let scale = twos.max(fives);
            let mult_bits = (scale - twos) as usize + ((scale - fives) as usize) * 3;
            if (num.bits() as usize).saturating_add(mult_bits) > MAX_NUM_BITS {
                return Ok(None);
            }
            if scale > twos {
                num *= two.pow(scale - twos);
            }
            if scale > fives {
                num *= five.pow(scale - fives);
            }
            let out = Self::normalized(num, scale);
            Ok(out.fits().then_some(out))
        }

        fn idiv(&self, other: &Self) -> Result<Option<BigInt>, ()> {
            if other.mantissa.is_zero() {
                return Err(());
            }
            let Some((a, b, _)) = self.align(other) else {
                return Ok(None);
            };
            let q = a / b;
            Ok(((q.bits() as usize) <= MAX_NUM_BITS).then_some(q))
        }

        fn rem(&self, other: &Self) -> Result<Option<Self>, ()> {
            if other.mantissa.is_zero() {
                return Err(());
            }
            let Some((a, b, scale)) = self.align(other) else {
                return Ok(None);
            };
            let out = Self::normalized(a % b, scale);
            Ok(out.fits().then_some(out))
        }

        fn neg(&self) -> Self {
            Self {
                mantissa: -&self.mantissa,
                scale: self.scale,
            }
        }

        fn abs(&self) -> Self {
            Self {
                mantissa: self.mantissa.abs(),
                scale: self.scale,
            }
        }

        fn floor_int(&self) -> Option<BigInt> {
            if self.scale == 0 {
                return Some(self.mantissa.clone());
            }
            if (self.scale as usize) * 4 > MAX_NUM_BITS {
                return None;
            }
            let d = BigInt::from(10u32).pow(self.scale);
            Some(self.mantissa.div_floor(&d))
        }

        fn ceil_int(&self) -> Option<BigInt> {
            if self.scale == 0 {
                return Some(self.mantissa.clone());
            }
            if (self.scale as usize) * 4 > MAX_NUM_BITS {
                return None;
            }
            let d = BigInt::from(10u32).pow(self.scale);
            Some(-((-&self.mantissa).div_floor(&d)))
        }

        /// XPath `fn:round`: rounds halfway values toward `+∞`.
        fn round_half_pos_inf(&self) -> Option<BigInt> {
            if self.scale == 0 {
                return Some(self.mantissa.clone());
            }
            if (self.scale as usize) * 4 > MAX_NUM_BITS {
                return None;
            }
            let d = BigInt::from(10u32).pow(self.scale);
            let half_d = &d >> 1;
            let sum: BigInt = &self.mantissa + half_d;
            Some(sum.div_floor(&d))
        }

        fn cmp_exact(&self, other: &Self) -> Option<CmpOrdering> {
            let (a, b, _) = self.align(other)?;
            Some(a.cmp(&b))
        }

        fn to_lexical(&self) -> String {
            if self.scale == 0 {
                return self.mantissa.to_string();
            }
            let neg = self.mantissa.is_negative();
            let digits = self.mantissa.magnitude().to_string();
            let scale = self.scale as usize;
            let sign = if neg { "-" } else { "" };
            if digits.len() <= scale {
                format!("{sign}0.{}{digits}", "0".repeat(scale - digits.len()))
            } else {
                let split = digits.len() - scale;
                format!("{sign}{}.{}", &digits[..split], &digits[split..])
            }
        }

        fn to_f32(&self) -> Option<f32> {
            self.to_lexical().parse::<f32>().ok()
        }

        fn to_f64(&self) -> Option<f64> {
            self.to_lexical().parse::<f64>().ok()
        }
    }

    /// XPath numeric value preserving its exact datatype family for numeric type promotion.
    #[derive(Clone, Debug)]
    pub(super) enum Num {
        Int(BigInt),
        Decimal(Decimal),
        Float(f32),
        Double(f64),
    }

    enum ParseNum {
        Ok(Num),
        NotNumeric,
        Unknown,
    }

    fn number(lit: &Literal, s: &Scratch<'_>) -> Result<ParseNum, WorkStop> {
        Ok(match literal_value(lit, s)? {
            Some(value) => parse_num(lit, &value),
            None => ParseNum::Unknown,
        })
    }

    fn parse_num(lit: &Literal, value: &LiteralValue<'_>) -> ParseNum {
        let LiteralValue::Decoded(dval) = value else {
            return ParseNum::NotNumeric;
        };
        if lit.language().is_some() {
            return ParseNum::NotNumeric;
        }
        let dt = lit.datatype();
        if dt == crate::vocab::OWL_RATIONAL {
            return ParseNum::Unknown;
        }
        let Some(local) = dt.strip_prefix(crate::vocab::XSD) else {
            return match dval {
                DVal::Real(_) | DVal::Float(_) | DVal::Double(_) => ParseNum::Unknown,
                _ => ParseNum::NotNumeric,
            };
        };
        let lex = lit.value();
        match local {
            "integer" | "nonNegativeInteger" | "nonPositiveInteger" | "positiveInteger"
            | "negativeInteger" | "long" | "int" | "short" | "byte" | "unsignedLong"
            | "unsignedInt" | "unsignedShort" | "unsignedByte" => {
                if lex.len() > dtval::MAX_DIGITS {
                    return ParseNum::Unknown;
                }
                let s = lex.strip_prefix('+').unwrap_or(lex);
                match BigInt::parse_bytes(s.as_bytes(), 10) {
                    Some(i) => ParseNum::Ok(Num::Int(i)),
                    None => ParseNum::Unknown,
                }
            }
            "decimal" => match Decimal::parse(lex) {
                Some(d) => ParseNum::Ok(Num::Decimal(d)),
                None => ParseNum::Unknown,
            },
            "float" => match dval {
                DVal::Float(key) => ParseNum::Ok(Num::Float(dtval::float_from_key(*key))),
                _ => ParseNum::Unknown,
            },
            "double" => match dval {
                DVal::Double(key) => ParseNum::Ok(Num::Double(dtval::double_from_key(*key))),
                _ => ParseNum::Unknown,
            },
            _ => ParseNum::NotNumeric,
        }
    }

    fn to_decimal(n: &Num) -> Option<Decimal> {
        match n {
            Num::Int(i) => Some(Decimal::from_int(i.clone())),
            Num::Decimal(d) => Some(d.clone()),
            _ => None,
        }
    }

    fn to_f32(n: &Num) -> Option<f32> {
        match n {
            Num::Int(i) => i.to_string().parse::<f32>().ok(),
            Num::Decimal(d) => d.to_f32(),
            Num::Float(f) => Some(*f),
            Num::Double(_) => None,
        }
    }

    fn to_f64(n: &Num) -> Option<f64> {
        match n {
            Num::Int(i) => i.to_string().parse::<f64>().ok(),
            Num::Decimal(d) => d.to_f64(),
            Num::Float(f) => Some(f64::from(*f)),
            Num::Double(d) => Some(*d),
        }
    }

    fn format_f32(f: f32) -> String {
        if f.is_nan() {
            "NaN".to_owned()
        } else if f.is_infinite() {
            if f.is_sign_positive() {
                "INF".to_owned()
            } else {
                "-INF".to_owned()
            }
        } else {
            f.to_string()
        }
    }

    fn format_f64(f: f64) -> String {
        if f.is_nan() {
            "NaN".to_owned()
        } else if f.is_infinite() {
            if f.is_sign_positive() {
                "INF".to_owned()
            } else {
                "-INF".to_owned()
            }
        } else {
            f.to_string()
        }
    }

    const XSD_DOUBLE: &str = "http://www.w3.org/2001/XMLSchema#double";

    fn num_literal(n: Num) -> Literal {
        match n {
            Num::Int(i) => Literal::typed(i.to_string(), crate::vocab::XSD_INTEGER),
            Num::Decimal(d) => Literal::typed(d.to_lexical(), crate::vocab::XSD_DECIMAL),
            Num::Float(f) => Literal::typed(format_f32(f), crate::vocab::XSD_FLOAT),
            Num::Double(d) => Literal::typed(format_f64(d), XSD_DOUBLE),
        }
    }

    /// XPath `fn:round` on `f32`: halves round toward `+∞`, `[-0.5, 0.0)` rounds to `-0.0`.
    fn xpath_round_f32(x: f32) -> f32 {
        if x.is_nan() || x.is_infinite() || x == 0.0 {
            return x;
        }
        if (-0.5..0.0).contains(&x) {
            return -0.0;
        }
        let f = x.floor();
        if x - f >= 0.5 { f + 1.0 } else { f }
    }

    /// XPath `fn:round` on `f64`: halves round toward `+∞`, `[-0.5, 0.0)` rounds to `-0.0`.
    fn xpath_round_f64(x: f64) -> f64 {
        if x.is_nan() || x.is_infinite() || x == 0.0 {
            return x;
        }
        if (-0.5..0.0).contains(&x) {
            return -0.0;
        }
        let f = x.floor();
        if x - f >= 0.5 { f + 1.0 } else { f }
    }

    /// Converts a finite `f64` truncated toward zero into an exact `BigInt`, returning `None`
    /// on non-finite values or when the integer exceeds `MAX_NUM_BITS`.
    fn f64_to_bigint_trunc(q: f64) -> Option<BigInt> {
        if !q.is_finite() {
            return None;
        }
        let q = q.trunc();
        if q == 0.0 {
            return Some(BigInt::zero());
        }
        let bits = q.to_bits();
        let neg = (bits >> 63) != 0;
        let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
        if exp < 0 {
            return Some(BigInt::zero());
        }
        if (exp as usize) >= MAX_NUM_BITS {
            return None;
        }
        let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
        let shift = exp - 52;
        let mag = if shift >= 0 {
            BigInt::from(mantissa) << (shift as usize)
        } else {
            BigInt::from(mantissa >> ((-shift) as u32))
        };
        Some(if neg { -mag } else { mag })
    }

    enum ParseStr<'a> {
        Ok(&'a str),
        NotString,
        Unknown,
    }

    use dtval::{BorrowedSpelling, borrowed_spelling};

    enum LiteralValue<'a> {
        String(&'a str),
        Xml(&'a str),
        Decoded(DVal),
    }

    fn literal_value<'a>(
        lit: &'a Literal,
        s: &Scratch<'_>,
    ) -> Result<Option<LiteralValue<'a>>, WorkStop> {
        let limits = s.limits;
        match borrowed_spelling(lit) {
            Some(BorrowedSpelling::Xml(xml)) => {
                use sparkles_ontology::xml_literal::{lexical_checked, lexical_scratch_checked};
                // Intake prepays one spelling. The estimator makes one linear scan.
                // Recognition reports its actual work, including repeated key and scope
                // operations. Charge only the part beyond the prepaid spelling.
                let bytes = lexical_scratch_checked(xml, &mut |_| poll(limits))?;
                let mut parser = Held::new(s.meter);
                parser.grow(bytes, limits)?;
                let mut prepaid = xml.len();
                let valid = lexical_checked(xml, &mut |units| {
                    poll(limits)?;
                    let covered = units.min(prepaid);
                    prepaid -= covered;
                    if s.charge(units - covered) > SWRL_WORK_BUDGET {
                        Err(WorkStop::Declined)
                    } else {
                        Ok(())
                    }
                })?;
                Ok(valid.then_some(LiteralValue::Xml(xml)))
            }
            Some(BorrowedSpelling::String { kind, text }) => {
                Ok(dtval::valid_string(kind, text, &mut |_| poll(limits))?
                    .then_some(LiteralValue::String(text)))
            }
            // Callers precharge the lexical payload. The decoder uses a bounded number
            // of passes over it and polls within each pass.
            None => {
                Ok(dtval::of_literal_checked(lit, &mut |_| poll(limits))?
                    .map(LiteralValue::Decoded))
            }
        }
    }

    fn parse_string<'a>(lit: &'a Literal, s: &Scratch<'_>) -> Result<ParseStr<'a>, WorkStop> {
        Ok(match literal_value(lit, s)? {
            Some(LiteralValue::String(text)) => ParseStr::Ok(text),
            Some(_) => ParseStr::NotString,
            None => ParseStr::Unknown,
        })
    }

    fn copy_text(text: &str, limits: &Limits) -> Result<String, Error> {
        dtval::copy_text(text, &mut |_| poll(limits))
    }

    // Rust's only contextual default case mapping is capital sigma. Probe
    // the standard mapping with a cased prefix and with/without a cased
    // suffix to distinguish cased, uncased and case-ignorable neighbours.
    // This keeps the Unicode tables in sync with str::to_lowercase.
    fn cased_neighbour(chars: impl Iterator<Item = char>, limits: &Limits) -> Result<bool, Error> {
        for (i, ch) in chars.enumerate() {
            if i != 0 && i.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            if format!("AΣ{ch}").to_lowercase().starts_with("aσ") {
                return Ok(true);
            }
            if format!("AΣ{ch}A").to_lowercase().starts_with("aς") {
                return Ok(false);
            }
        }
        Ok(false)
    }

    fn change_case(text: &str, upper: bool, limits: &Limits) -> Result<String, Error> {
        if text.len() <= RANGE_POLL_STEP {
            return Ok(if upper {
                text.to_uppercase()
            } else {
                text.to_lowercase()
            });
        }
        let mut out = String::with_capacity(text.len());
        for (i, (pos, ch)) in text.char_indices().enumerate() {
            if i.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            if upper {
                out.extend(ch.to_uppercase());
            } else if ch == 'Σ'
                && cased_neighbour(text[..pos].chars().rev(), limits)?
                && !cased_neighbour(text[pos + ch.len_utf8()..].chars(), limits)?
            {
                out.push('ς');
            } else {
                out.extend(ch.to_lowercase());
            }
        }
        Ok(out)
    }

    fn cmp_bytes(a: &[u8], b: &[u8], limits: &Limits) -> Result<CmpOrdering, Error> {
        let common = a.len().min(b.len());
        for (left, right) in a[..common]
            .chunks(RANGE_POLL_STEP)
            .zip(b[..common].chunks(RANGE_POLL_STEP))
        {
            let order = left.cmp(right);
            if order != CmpOrdering::Equal {
                return Ok(order);
            }
            if left.len() == RANGE_POLL_STEP {
                poll(limits)?;
            }
        }
        Ok(a.len().cmp(&b.len()))
    }

    fn equal_bytes(a: &[u8], b: &[u8], limits: &Limits) -> Result<bool, Error> {
        Ok(a.len() == b.len() && cmp_bytes(a, b, limits)? == CmpOrdering::Equal)
    }

    // Compute one maximal suffix for the Two-Way critical factorization.
    // Opposite byte orders find the two candidates in linear time.
    fn maximal_suffix<E>(
        pattern: &[u8],
        smaller: CmpOrdering,
        tick: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(usize, usize), E> {
        let (mut cut, mut candidate, mut offset, mut period) = (0, 1, 0, 1);
        while candidate + offset < pattern.len() {
            tick()?;
            let order = pattern[candidate + offset].cmp(&pattern[cut + offset]);
            if order == smaller {
                candidate += offset + 1;
                offset = 0;
                period = candidate - cut;
            } else if order == CmpOrdering::Equal {
                if offset + 1 == period {
                    candidate += period;
                    offset = 0;
                } else {
                    offset += 1;
                }
            } else {
                cut = candidate;
                candidate += 1;
                offset = 0;
                period = 1;
            }
        }
        Ok((cut, period))
    }

    // Two-Way substring search uses constant scratch space and skips the known
    // periodic overlap after a shift. Byte matches of valid UTF-8 start at
    // character boundaries. Poll both factorization and the matching loops.
    fn contains(text: &str, pattern: &str, limits: &Limits) -> Result<bool, Error> {
        if pattern.is_empty() || pattern.len() > text.len() {
            return Ok(pattern.is_empty());
        }
        if text.len() <= RANGE_POLL_STEP {
            return Ok(text.contains(pattern));
        }
        let text = text.as_bytes();
        let pattern = pattern.as_bytes();
        let mut steps = 0usize;
        let mut tick = || {
            steps += 1;
            if steps.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            Ok::<(), Error>(())
        };
        let forward = maximal_suffix(pattern, CmpOrdering::Less, &mut tick)?;
        let reverse = maximal_suffix(pattern, CmpOrdering::Greater, &mut tick)?;
        let (cut, period) = if forward.0 >= reverse.0 {
            forward
        } else {
            reverse
        };
        let (shift, overlap) =
            if equal_bytes(&pattern[..cut], &pattern[period..period + cut], limits)? {
                (period, pattern.len() - period)
            } else {
                (cut.max(pattern.len() - cut + 1), 0)
            };
        let (mut start, mut memory) = (0, 0);
        while start <= text.len() - pattern.len() {
            let window = &text[start..start + pattern.len()];
            let mut right = cut.max(memory);
            while right < pattern.len() {
                tick()?;
                if pattern[right] != window[right] {
                    break;
                }
                right += 1;
            }
            if right < pattern.len() {
                start += right - cut + 1;
                memory = 0;
                continue;
            }
            let mut left = cut;
            while left > memory {
                tick()?;
                if pattern[left - 1] != window[left - 1] {
                    break;
                }
                left -= 1;
            }
            if left <= memory {
                return Ok(true);
            }
            start += shift;
            memory = overlap;
        }
        Ok(false)
    }

    // Borrowed operands need no payload grant here. XML recognition owns its parser grant.
    pub(super) fn value_scratch(lit: &Literal, limits: &Limits) -> Result<usize, Error> {
        if borrowed_spelling(lit).is_none() {
            dtval::decoder_scratch(lit, &mut |_| poll(limits))
        } else {
            Ok(0)
        }
    }

    pub(super) fn metered_eq(
        a: &Literal,
        b: &Literal,
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        if !s.spend(literal_payload(a).saturating_add(literal_payload(b)))? {
            return Ok(None);
        }
        let mut held = Held::new(s.meter);
        held.grow(
            value_scratch(a, s.limits)?.saturating_add(value_scratch(b, s.limits)?),
            s.limits,
        )?;
        Ok(work_result(literal_eq(a, b, s))?.flatten())
    }

    enum ParseBool {
        Ok(bool),
        NotBool,
        Unknown,
    }

    fn parse_bool(lit: &Literal, s: &Scratch<'_>) -> Result<ParseBool, WorkStop> {
        Ok(match literal_value(lit, s)? {
            Some(LiteralValue::Decoded(DVal::Bool(b))) => ParseBool::Ok(b),
            Some(_) => ParseBool::NotBool,
            None => ParseBool::Unknown,
        })
    }

    impl LiteralValue<'_> {
        fn equal(&self, other: &Self, limits: &Limits) -> Result<bool, Error> {
            match (self, other) {
                (Self::String(a), Self::String(b)) | (Self::Xml(a), Self::Xml(b)) => {
                    equal_bytes(a.as_bytes(), b.as_bytes(), limits)
                }
                (Self::Decoded(a), Self::Decoded(b)) => a.eq_checked(b, &mut |_| poll(limits)),
                _ => Ok(false),
            }
        }
    }

    fn literal_eq(a: &Literal, b: &Literal, s: &Scratch<'_>) -> Result<Option<bool>, WorkStop> {
        let (Some(a), Some(b)) = (literal_value(a, s)?, literal_value(b, s)?) else {
            return Ok(None);
        };
        Ok(Some(a.equal(&b, s.limits)?))
    }

    #[cfg(test)]
    pub(super) fn owl_literal_eq(a: &Literal, b: &Literal) -> Option<bool> {
        let meter = Meter::new(None);
        let limits = Limits::default();
        literal_eq(
            a,
            b,
            &Scratch {
                meter: &meter,
                limits: &limits,
                work: Default::default(),
            },
        )
        .unwrap()
    }

    fn same_num_family(a: &Num, b: &Num) -> bool {
        matches!(
            (a, b),
            (Num::Int(_) | Num::Decimal(_), Num::Int(_) | Num::Decimal(_))
                | (Num::Float(_), Num::Float(_))
                | (Num::Double(_), Num::Double(_))
        )
    }

    enum NumCmp {
        Ord(CmpOrdering),
        Unordered, // e.g. NaN
        Unknown,
    }

    fn xpath_cmp_num(a: &Num, b: &Num) -> NumCmp {
        match (a, b) {
            (Num::Int(x), Num::Int(y)) => NumCmp::Ord(x.cmp(y)),
            (Num::Int(_) | Num::Decimal(_), Num::Int(_) | Num::Decimal(_)) => {
                let (Some(da), Some(db)) = (to_decimal(a), to_decimal(b)) else {
                    return NumCmp::Unknown;
                };
                match da.cmp_exact(&db) {
                    Some(ord) => NumCmp::Ord(ord),
                    None => NumCmp::Unknown,
                }
            }
            (Num::Double(_), _) | (_, Num::Double(_)) => {
                let (Some(da), Some(db)) = (to_f64(a), to_f64(b)) else {
                    return NumCmp::Unknown;
                };
                match da.partial_cmp(&db) {
                    Some(ord) => NumCmp::Ord(ord),
                    None => NumCmp::Unordered,
                }
            }
            (Num::Float(_), _) | (_, Num::Float(_)) => {
                let (Some(fa), Some(fb)) = (to_f32(a), to_f32(b)) else {
                    return NumCmp::Unknown;
                };
                match fa.partial_cmp(&fb) {
                    Some(ord) => NumCmp::Ord(ord),
                    None => NumCmp::Unordered,
                }
            }
        }
    }

    fn eval_comparison(
        op: &str,
        a: &Literal,
        b: &Literal,
        s: &Scratch<'_>,
    ) -> Result<EvalResult, WorkStop> {
        let limits = s.limits;
        let (Some(va), Some(vb)) = (literal_value(a, s)?, literal_value(b, s)?) else {
            return Ok(EvalResult::Unknown);
        };
        if let (ParseNum::Ok(na), ParseNum::Ok(nb)) = (parse_num(a, &va), parse_num(b, &vb)) {
            let cmp = xpath_cmp_num(&na, &nb);
            return Ok(match op {
                "equal" => match cmp {
                    NumCmp::Ord(CmpOrdering::Equal) => {
                        if same_num_family(&na, &nb) {
                            EvalResult::True
                        } else {
                            // XPath op:numeric-equal promotes mixed real/float/double, whereas
                            // OWL 2 keeps their value spaces disjoint; decline cleanly.
                            EvalResult::Unknown
                        }
                    }
                    NumCmp::Ord(_) | NumCmp::Unordered => EvalResult::False,
                    NumCmp::Unknown => EvalResult::Unknown,
                },
                "notEqual" => match cmp {
                    NumCmp::Ord(CmpOrdering::Equal) => {
                        if same_num_family(&na, &nb) {
                            EvalResult::False
                        } else {
                            EvalResult::Unknown
                        }
                    }
                    NumCmp::Ord(_) | NumCmp::Unordered => EvalResult::True,
                    NumCmp::Unknown => EvalResult::Unknown,
                },
                "lessThan" => match cmp {
                    NumCmp::Ord(CmpOrdering::Less) => EvalResult::True,
                    NumCmp::Ord(_) | NumCmp::Unordered => EvalResult::False,
                    NumCmp::Unknown => EvalResult::Unknown,
                },
                "lessThanOrEqual" => match cmp {
                    NumCmp::Ord(CmpOrdering::Less | CmpOrdering::Equal) => EvalResult::True,
                    NumCmp::Ord(_) | NumCmp::Unordered => EvalResult::False,
                    NumCmp::Unknown => EvalResult::Unknown,
                },
                "greaterThan" => match cmp {
                    NumCmp::Ord(CmpOrdering::Greater) => EvalResult::True,
                    NumCmp::Ord(_) | NumCmp::Unordered => EvalResult::False,
                    NumCmp::Unknown => EvalResult::Unknown,
                },
                "greaterThanOrEqual" => match cmp {
                    NumCmp::Ord(CmpOrdering::Greater | CmpOrdering::Equal) => EvalResult::True,
                    NumCmp::Ord(_) | NumCmp::Unordered => EvalResult::False,
                    NumCmp::Unknown => EvalResult::Unknown,
                },
                _ => EvalResult::Unknown,
            });
        }
        use LiteralValue::{Decoded, String};
        let ord = match (&va, &vb) {
            (Decoded(DVal::Real(qa)), Decoded(DVal::Real(qb))) => Some(qa.cmp(qb)),
            (
                Decoded(DVal::Real(_) | DVal::Float(_) | DVal::Double(_)),
                Decoded(DVal::Real(_) | DVal::Float(_) | DVal::Double(_)),
            ) => {
                // A numeric operand (such as an owl:rational) could not be promoted.
                return Ok(EvalResult::Unknown);
            }
            (String(a), String(b)) => Some(cmp_bytes(a.as_bytes(), b.as_bytes(), limits)?),
            (Decoded(DVal::Lang(sa, ta)), Decoded(DVal::Lang(sb, tb)))
                if equal_bytes(ta.as_bytes(), tb.as_bytes(), limits)? =>
            {
                Some(cmp_bytes(sa.as_bytes(), sb.as_bytes(), limits)?)
            }
            (Decoded(DVal::Bool(ba)), Decoded(DVal::Bool(bb))) => Some(ba.cmp(bb)),
            (Decoded(DVal::Time(qa, oa)), Decoded(DVal::Time(qb, ob))) => {
                if oa.is_some() == ob.is_some() {
                    Some(qa.cmp(qb))
                } else {
                    return Ok(EvalResult::Unknown);
                }
            }
            _ => None,
        };
        let equal = match ord {
            Some(order) => order == CmpOrdering::Equal,
            None => va.equal(&vb, limits)?,
        };
        let holds = match op {
            "equal" => equal,
            "notEqual" => !equal,
            "lessThanOrEqual" | "greaterThanOrEqual" if equal => true,
            _ if matches!(
                (&va, &vb),
                (Decoded(DVal::Lang(..)), Decoded(DVal::Lang(..)) | String(_))
                    | (String(_), Decoded(DVal::Lang(..)))
            ) && ord.is_none() =>
            {
                return Ok(EvalResult::Unknown);
            }
            "lessThan" => ord == Some(CmpOrdering::Less),
            "lessThanOrEqual" => matches!(ord, Some(CmpOrdering::Less | CmpOrdering::Equal)),
            "greaterThan" => ord == Some(CmpOrdering::Greater),
            "greaterThanOrEqual" => matches!(ord, Some(CmpOrdering::Greater | CmpOrdering::Equal)),
            _ => return Ok(EvalResult::Unknown),
        };
        Ok(if holds {
            EvalResult::True
        } else {
            EvalResult::False
        })
    }

    /// Outcome of evaluating a `swrlb:*` built-in atom given currently bound data arguments.
    pub(super) enum EvalResult {
        /// Holds without binding any new variable.
        True,
        /// Definitely does not hold.
        False,
        /// Holds and binds unbound argument at index `0` to `Literal`.
        BindFirst(Literal),
        /// Needs more variables to be bound before evaluation.
        Defer,
        /// Cannot be decided soundly (unknown datatype, ill-typed literal, precision/overflow,
        /// non-terminating decimal division, timezone-incomparable dateTimes, etc.).
        Unknown,
    }

    fn binop_add_mul(op: &str, a: Num, b: Num) -> Option<Num> {
        let is_add = op == "add";
        match (a, b) {
            (Num::Int(x), Num::Int(y)) => {
                if (x.bits() as usize).saturating_add(if is_add { 1 } else { y.bits() as usize })
                    > MAX_NUM_BITS
                {
                    return None;
                }
                let res = if is_add { x + y } else { x * y };
                ((res.bits() as usize) <= MAX_NUM_BITS).then_some(Num::Int(res))
            }
            (a @ (Num::Int(_) | Num::Decimal(_)), b @ (Num::Int(_) | Num::Decimal(_))) => {
                let da = to_decimal(&a)?;
                let db = to_decimal(&b)?;
                let res = if is_add { da.add(&db)? } else { da.mul(&db)? };
                Some(Num::Decimal(res))
            }
            (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                let da = to_f64(&a)?;
                let db = to_f64(&b)?;
                Some(Num::Double(if is_add { da + db } else { da * db }))
            }
            (a @ Num::Float(_), b) | (a, b @ Num::Float(_)) => {
                let fa = to_f32(&a)?;
                let fb = to_f32(&b)?;
                Some(Num::Float(if is_add { fa + fb } else { fa * fb }))
            }
        }
    }

    #[cfg(test)]
    pub(super) fn eval(iri: &str, args: &[Option<&Literal>]) -> EvalResult {
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        evaluate(iri, args, &s, &mut Held::new(&meter)).unwrap()
    }

    pub(super) fn evaluate(
        iri: &str,
        args: &[Option<&Literal>],
        scratch: &Scratch<'_>,
        held: &mut Held<'_>,
    ) -> Result<EvalResult, WorkStop> {
        let Some(local) = iri.strip_prefix(SWRLB) else {
            return Ok(EvalResult::Unknown);
        };
        // Include both buffers during geometric growth. Lowercasing a final
        // Greek sigma is contextual, but its two spellings have equal byte
        // length. The conversion polls independently of this sizing pass.
        let case_bytes = |index: usize| -> Result<usize, Error> {
            let Some(Some(lit)) = args.get(index) else {
                return Ok(0);
            };
            let text = lit.value();
            let mut bytes = 0usize;
            for (idx, ch) in text.chars().enumerate() {
                if idx.is_multiple_of(RANGE_POLL_STEP) {
                    poll(scratch.limits)?;
                }
                let mapped = if local == "upperCase" {
                    ch.to_uppercase().map(char::len_utf8).sum::<usize>()
                } else {
                    ch.to_lowercase().map(char::len_utf8).sum::<usize>()
                };
                bytes = bytes.saturating_add(mapped);
            }
            Ok(bytes.max(text.len()).saturating_mul(3).saturating_add(16))
        };
        let mut concat_bytes = 0usize;
        let output = match local {
            "stringConcat" => {
                for (idx, lit) in args.iter().skip(1).enumerate() {
                    if idx.is_multiple_of(RANGE_POLL_STEP) {
                        poll(scratch.limits)?;
                    }
                    let Some(lit) = lit else {
                        return Ok(EvalResult::Defer);
                    };
                    concat_bytes = concat_bytes.saturating_add(lit.value().len());
                }
                concat_bytes
            }
            "normalizeSpace" | "substring" => args
                .get(1)
                .copied()
                .flatten()
                .map_or(0, |l| l.value().len()),
            "upperCase" | "lowerCase" => case_bytes(1)?,
            "stringEqualIgnoreCase" | "containsIgnoreCase" => {
                case_bytes(0)?.saturating_add(case_bytes(1)?)
            }
            "booleanNot" | "stringLength" => 64,
            // A decimal digit takes more than three bits. Allow the sign,
            // decimal point, zero padding and overlapping formatting buffers.
            _ if binds_first(iri) => 4 * (MAX_NUM_BITS.div_ceil(3).max(MAX_DEC_SCALE as usize) + 4),
            _ => 0,
        };
        // check_or_bind can compare the generated value with an existing slot.
        let copies = if binds_first(iri) && args.first().is_some_and(Option::is_some) {
            2
        } else {
            1
        };
        held.grow(
            output.saturating_mul(copies).saturating_add(128),
            scratch.limits,
        )?;
        let mut capacity = 0usize;
        let mut string_literal = |text: String| {
            capacity = text.capacity();
            Literal::simple(text)
        };
        let check_or_bind = |slot0: Option<&Literal>,
                             computed: Literal|
         -> Result<EvalResult, WorkStop> {
            let limits = scratch.limits;
            let Some(existing) = slot0 else {
                if computed.datatype() != crate::vocab::XSD_STRING {
                    let nan = match number(&computed, scratch)? {
                        ParseNum::Ok(Num::Float(f)) => f.is_nan(),
                        ParseNum::Ok(Num::Double(d)) => d.is_nan(),
                        _ => false,
                    };
                    if nan {
                        return Ok(EvalResult::Unknown);
                    }
                }
                return Ok(EvalResult::BindFirst(computed));
            };
            let (Some(ve), Some(vc)) = (
                literal_value(existing, scratch)?,
                literal_value(&computed, scratch)?,
            ) else {
                return Ok(EvalResult::Unknown);
            };
            let equal = ve.equal(&vc, limits)?;
            Ok(
                if let (ParseNum::Ok(ne), ParseNum::Ok(nc)) =
                    (parse_num(existing, &ve), parse_num(&computed, &vc))
                {
                    match xpath_cmp_num(&ne, &nc) {
                        NumCmp::Ord(CmpOrdering::Equal) if same_num_family(&ne, &nc) && equal => {
                            EvalResult::True
                        }
                        NumCmp::Ord(CmpOrdering::Less | CmpOrdering::Greater) => EvalResult::False,
                        NumCmp::Unordered if !equal => EvalResult::False,
                        // Decline when XPath promotion or NaN semantics disagree with OWL identity.
                        _ => EvalResult::Unknown,
                    }
                } else if equal {
                    EvalResult::True
                } else {
                    EvalResult::False
                },
            )
        };
        let result = match local {
            "equal" | "notEqual" | "lessThan" | "lessThanOrEqual" | "greaterThan"
            | "greaterThanOrEqual" => {
                if args.len() != 2 {
                    return Ok(EvalResult::Unknown);
                }
                let (Some(a), Some(b)) = (args[0], args[1]) else {
                    return Ok(EvalResult::Defer);
                };
                eval_comparison(local, a, b, scratch)?
            }
            "add" | "multiply" => {
                if args.len() < 3 {
                    return Ok(EvalResult::Unknown);
                }
                if args[1..].iter().any(Option::is_none) {
                    return Ok(EvalResult::Defer);
                }
                let mut iter = args[1..].iter().flatten();
                let first = iter.next().expect("args.len() >= 3");
                let mut acc = match number(first, scratch)? {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return Ok(EvalResult::False),
                    ParseNum::Unknown => return Ok(EvalResult::Unknown),
                };
                for (idx, lit) in iter.enumerate() {
                    if idx.is_multiple_of(RANGE_POLL_STEP) {
                        poll(scratch.limits)?;
                    }
                    let n = match number(lit, scratch)? {
                        ParseNum::Ok(n) => n,
                        ParseNum::NotNumeric => return Ok(EvalResult::False),
                        ParseNum::Unknown => return Ok(EvalResult::Unknown),
                    };
                    let Some(next) = binop_add_mul(local, acc, n) else {
                        return Ok(EvalResult::Unknown);
                    };
                    acc = next;
                }
                check_or_bind(args[0], num_literal(acc))?
            }
            "subtract" | "divide" | "integerDivide" | "mod" => {
                if args.len() != 3 {
                    return Ok(EvalResult::Unknown);
                }
                let (Some(a), Some(b)) = (args[1], args[2]) else {
                    return Ok(EvalResult::Defer);
                };
                let na = match number(a, scratch)? {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return Ok(EvalResult::False),
                    ParseNum::Unknown => return Ok(EvalResult::Unknown),
                };
                let nb = match number(b, scratch)? {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return Ok(EvalResult::False),
                    ParseNum::Unknown => return Ok(EvalResult::Unknown),
                };
                let res = match local {
                    "subtract" => match (na, nb) {
                        (Num::Int(x), Num::Int(y)) => {
                            let r = x - y;
                            if (r.bits() as usize) > MAX_NUM_BITS {
                                return Ok(EvalResult::Unknown);
                            }
                            Num::Int(r)
                        }
                        (
                            a @ (Num::Int(_) | Num::Decimal(_)),
                            b @ (Num::Int(_) | Num::Decimal(_)),
                        ) => {
                            let (Some(da), Some(db)) = (to_decimal(&a), to_decimal(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            let Some(r) = da.sub(&db) else {
                                return Ok(EvalResult::Unknown);
                            };
                            Num::Decimal(r)
                        }
                        (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                            let (Some(da), Some(db)) = (to_f64(&a), to_f64(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            Num::Double(da - db)
                        }
                        (a @ Num::Float(_), b) | (a, b @ Num::Float(_)) => {
                            let (Some(fa), Some(fb)) = (to_f32(&a), to_f32(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            Num::Float(fa - fb)
                        }
                    },
                    "divide" => match (na, nb) {
                        (
                            a @ (Num::Int(_) | Num::Decimal(_)),
                            b @ (Num::Int(_) | Num::Decimal(_)),
                        ) => {
                            let (Some(da), Some(db)) = (to_decimal(&a), to_decimal(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            match da.div(&db) {
                                Ok(Some(r)) => Num::Decimal(r),
                                Ok(None) => return Ok(EvalResult::Unknown),
                                Err(()) => return Ok(EvalResult::False),
                            }
                        }
                        (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                            let (Some(da), Some(db)) = (to_f64(&a), to_f64(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            Num::Double(da / db)
                        }
                        (a @ Num::Float(_), b) | (a, b @ Num::Float(_)) => {
                            let (Some(fa), Some(fb)) = (to_f32(&a), to_f32(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            Num::Float(fa / fb)
                        }
                    },
                    "integerDivide" => match (na, nb) {
                        (Num::Int(x), Num::Int(y)) => {
                            if y.is_zero() {
                                return Ok(EvalResult::False);
                            }
                            Num::Int(x / y)
                        }
                        (
                            a @ (Num::Int(_) | Num::Decimal(_)),
                            b @ (Num::Int(_) | Num::Decimal(_)),
                        ) => {
                            let (Some(da), Some(db)) = (to_decimal(&a), to_decimal(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            match da.idiv(&db) {
                                Ok(Some(q)) => Num::Int(q),
                                Ok(None) => return Ok(EvalResult::Unknown),
                                Err(()) => return Ok(EvalResult::False),
                            }
                        }
                        (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                            let (Some(da), Some(db)) = (to_f64(&a), to_f64(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            if !da.is_finite() || db.is_nan() || db == 0.0 {
                                return Ok(EvalResult::False);
                            }
                            if db.is_infinite() {
                                Num::Int(BigInt::zero())
                            } else {
                                let Some(q) = f64_to_bigint_trunc(da / db) else {
                                    return Ok(EvalResult::Unknown);
                                };
                                Num::Int(q)
                            }
                        }
                        (a @ Num::Float(_), b) | (a, b @ Num::Float(_)) => {
                            let (Some(fa), Some(fb)) = (to_f32(&a), to_f32(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            if !fa.is_finite() || fb.is_nan() || fb == 0.0 {
                                return Ok(EvalResult::False);
                            }
                            if fb.is_infinite() {
                                Num::Int(BigInt::zero())
                            } else {
                                let Some(q) = f64_to_bigint_trunc(f64::from(fa / fb)) else {
                                    return Ok(EvalResult::Unknown);
                                };
                                Num::Int(q)
                            }
                        }
                    },
                    "mod" => match (na, nb) {
                        (Num::Int(x), Num::Int(y)) => {
                            if y.is_zero() {
                                return Ok(EvalResult::False);
                            }
                            Num::Int(x % y)
                        }
                        (
                            a @ (Num::Int(_) | Num::Decimal(_)),
                            b @ (Num::Int(_) | Num::Decimal(_)),
                        ) => {
                            let (Some(da), Some(db)) = (to_decimal(&a), to_decimal(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            match da.rem(&db) {
                                Ok(Some(r)) => Num::Decimal(r),
                                Ok(None) => return Ok(EvalResult::Unknown),
                                Err(()) => return Ok(EvalResult::False),
                            }
                        }
                        (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                            let (Some(da), Some(db)) = (to_f64(&a), to_f64(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            let r = if da.is_nan() || db.is_nan() || da.is_infinite() || db == 0.0 {
                                f64::NAN
                            } else if db.is_infinite() {
                                da
                            } else {
                                da % db
                            };
                            Num::Double(r)
                        }
                        (a @ Num::Float(_), b) | (a, b @ Num::Float(_)) => {
                            let (Some(fa), Some(fb)) = (to_f32(&a), to_f32(&b)) else {
                                return Ok(EvalResult::Unknown);
                            };
                            let r = if fa.is_nan() || fb.is_nan() || fa.is_infinite() || fb == 0.0 {
                                f32::NAN
                            } else if fb.is_infinite() {
                                fa
                            } else {
                                fa % fb
                            };
                            Num::Float(r)
                        }
                    },
                    _ => return Ok(EvalResult::Unknown),
                };
                check_or_bind(args[0], num_literal(res))?
            }
            "unaryPlus" | "unaryMinus" | "abs" | "ceiling" | "floor" | "round" => {
                if args.len() != 2 {
                    return Ok(EvalResult::Unknown);
                }
                let Some(a) = args[1] else {
                    return Ok(EvalResult::Defer);
                };
                let na = match number(a, scratch)? {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return Ok(EvalResult::False),
                    ParseNum::Unknown => return Ok(EvalResult::Unknown),
                };
                let res = match local {
                    "unaryPlus" => na,
                    "unaryMinus" => match na {
                        Num::Int(x) => Num::Int(-x),
                        Num::Decimal(d) => Num::Decimal(d.neg()),
                        Num::Float(f) => Num::Float(-f),
                        Num::Double(d) => Num::Double(-d),
                    },
                    "abs" => match na {
                        Num::Int(x) => Num::Int(x.abs()),
                        Num::Decimal(d) => Num::Decimal(d.abs()),
                        Num::Float(f) => Num::Float(f.abs()),
                        Num::Double(d) => Num::Double(d.abs()),
                    },
                    // XPath F&O §6.4.2-6.4.4: ceiling, floor, and round preserve input type,
                    // and round rounds halfway values toward `+∞`.
                    "ceiling" => match na {
                        Num::Int(x) => Num::Int(x),
                        Num::Decimal(d) => match d.ceil_int() {
                            Some(i) => Num::Decimal(Decimal::from_int(i)),
                            None => return Ok(EvalResult::Unknown),
                        },
                        Num::Float(f) => Num::Float(f.ceil()),
                        Num::Double(d) => Num::Double(d.ceil()),
                    },
                    "floor" => match na {
                        Num::Int(x) => Num::Int(x),
                        Num::Decimal(d) => match d.floor_int() {
                            Some(i) => Num::Decimal(Decimal::from_int(i)),
                            None => return Ok(EvalResult::Unknown),
                        },
                        Num::Float(f) => Num::Float(f.floor()),
                        Num::Double(d) => Num::Double(d.floor()),
                    },
                    "round" => match na {
                        Num::Int(x) => Num::Int(x),
                        Num::Decimal(d) => match d.round_half_pos_inf() {
                            Some(i) => Num::Decimal(Decimal::from_int(i)),
                            None => return Ok(EvalResult::Unknown),
                        },
                        Num::Float(f) => Num::Float(xpath_round_f32(f)),
                        Num::Double(d) => Num::Double(xpath_round_f64(d)),
                    },
                    _ => return Ok(EvalResult::Unknown),
                };
                check_or_bind(args[0], num_literal(res))?
            }
            "stringEqualIgnoreCase"
            | "contains"
            | "containsIgnoreCase"
            | "startsWith"
            | "endsWith" => {
                if args.len() != 2 {
                    return Ok(EvalResult::Unknown);
                }
                let (Some(a), Some(b)) = (args[0], args[1]) else {
                    return Ok(EvalResult::Defer);
                };
                let sa = match parse_string(a, scratch)? {
                    ParseStr::Ok(s) => s,
                    ParseStr::NotString => return Ok(EvalResult::False),
                    ParseStr::Unknown => return Ok(EvalResult::Unknown),
                };
                let sb = match parse_string(b, scratch)? {
                    ParseStr::Ok(s) => s,
                    ParseStr::NotString => return Ok(EvalResult::False),
                    ParseStr::Unknown => return Ok(EvalResult::Unknown),
                };
                let holds = match local {
                    "stringEqualIgnoreCase" | "containsIgnoreCase" => {
                        let a = change_case(sa, false, scratch.limits)?;
                        let b = change_case(sb, false, scratch.limits)?;
                        if local == "containsIgnoreCase" {
                            contains(&a, &b, scratch.limits)?
                        } else {
                            equal_bytes(a.as_bytes(), b.as_bytes(), scratch.limits)?
                        }
                    }
                    "contains" => contains(sa, sb, scratch.limits)?,
                    "startsWith" | "endsWith" => {
                        let start = if local == "startsWith" {
                            0
                        } else {
                            sa.len().saturating_sub(sb.len())
                        };
                        let end = (start + sb.len()).min(sa.len());
                        equal_bytes(&sa.as_bytes()[start..end], sb.as_bytes(), scratch.limits)?
                    }
                    _ => return Ok(EvalResult::Unknown),
                };
                if holds {
                    EvalResult::True
                } else {
                    EvalResult::False
                }
            }
            "stringConcat" => {
                if args.len() < 2 {
                    return Ok(EvalResult::Unknown);
                }
                let mut out = String::with_capacity(concat_bytes);
                for (idx, lit) in args[1..].iter().flatten().enumerate() {
                    if idx.is_multiple_of(RANGE_POLL_STEP) {
                        poll(scratch.limits)?;
                    }
                    let s = match parse_string(lit, scratch)? {
                        ParseStr::Ok(s) => s,
                        ParseStr::NotString => return Ok(EvalResult::False),
                        ParseStr::Unknown => return Ok(EvalResult::Unknown),
                    };
                    let mut rest = s;
                    while rest.len() > RANGE_POLL_STEP {
                        poll(scratch.limits)?;
                        let (chunk, tail) =
                            rest.split_at(rest.floor_char_boundary(RANGE_POLL_STEP));
                        out.push_str(chunk);
                        rest = tail;
                    }
                    out.push_str(rest);
                }
                check_or_bind(args[0], string_literal(out))?
            }
            "stringLength" | "upperCase" | "lowerCase" | "normalizeSpace" => {
                if args.len() != 2 {
                    return Ok(EvalResult::Unknown);
                }
                let Some(a) = args[1] else {
                    return Ok(EvalResult::Defer);
                };
                let s = match parse_string(a, scratch)? {
                    ParseStr::Ok(s) => s,
                    ParseStr::NotString => return Ok(EvalResult::False),
                    ParseStr::Unknown => return Ok(EvalResult::Unknown),
                };
                let lit = match local {
                    "stringLength" => {
                        let mut count = 0usize;
                        for (idx, _) in s.chars().enumerate() {
                            if idx.is_multiple_of(RANGE_POLL_STEP) {
                                poll(scratch.limits)?;
                            }
                            count = idx + 1;
                        }
                        Literal::typed(count.to_string(), crate::vocab::XSD_INTEGER)
                    }
                    "upperCase" | "lowerCase" => {
                        string_literal(change_case(s, local == "upperCase", scratch.limits)?)
                    }
                    "normalizeSpace" => {
                        let mut out = String::with_capacity(s.len());
                        let mut space = false;
                        for (idx, ch) in s.chars().enumerate() {
                            if idx.is_multiple_of(RANGE_POLL_STEP) {
                                poll(scratch.limits)?;
                            }
                            if matches!(ch, ' ' | '\t' | '\r' | '\n') {
                                space = !out.is_empty();
                            } else {
                                if space {
                                    out.push(' ');
                                }
                                out.push(ch);
                                space = false;
                            }
                        }
                        string_literal(out)
                    }
                    _ => return Ok(EvalResult::Unknown),
                };
                check_or_bind(args[0], lit)?
            }
            "substring" => {
                if args.len() != 3 && args.len() != 4 {
                    return Ok(EvalResult::Unknown);
                }
                let (Some(s_lit), Some(start_lit)) = (args[1], args[2]) else {
                    return Ok(EvalResult::Defer);
                };
                let len_opt = if args.len() == 4 {
                    let Some(l) = args[3] else {
                        return Ok(EvalResult::Defer);
                    };
                    Some(l)
                } else {
                    None
                };
                let s = match parse_string(s_lit, scratch)? {
                    ParseStr::Ok(s) => s,
                    ParseStr::NotString => return Ok(EvalResult::False),
                    ParseStr::Unknown => return Ok(EvalResult::Unknown),
                };
                let start_num = match number(start_lit, scratch)? {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return Ok(EvalResult::False),
                    ParseNum::Unknown => return Ok(EvalResult::Unknown),
                };
                let Some(start_d) = to_f64(&start_num) else {
                    return Ok(EvalResult::Unknown);
                };
                let start_r = xpath_round_f64(start_d);
                let end_r = if let Some(len_lit) = len_opt {
                    let len_num = match number(len_lit, scratch)? {
                        ParseNum::Ok(n) => n,
                        ParseNum::NotNumeric => return Ok(EvalResult::False),
                        ParseNum::Unknown => return Ok(EvalResult::Unknown),
                    };
                    let Some(len_d) = to_f64(&len_num) else {
                        return Ok(EvalResult::Unknown);
                    };
                    start_r + xpath_round_f64(len_d)
                } else {
                    f64::INFINITY
                };
                // XPath selects one-based character positions. NaN selects none.
                let mut sub = String::with_capacity(s.len());
                for (idx, ch) in s.chars().enumerate() {
                    if idx.is_multiple_of(RANGE_POLL_STEP) {
                        poll(scratch.limits)?;
                    }
                    let p = (idx + 1) as f64;
                    if p >= start_r && p < end_r {
                        sub.push(ch);
                    }
                }
                check_or_bind(args[0], string_literal(sub))?
            }
            "booleanNot" => {
                if args.len() != 2 {
                    return Ok(EvalResult::Unknown);
                }
                let Some(a) = args[1] else {
                    return Ok(EvalResult::Defer);
                };
                let b = match parse_bool(a, scratch)? {
                    ParseBool::Ok(b) => b,
                    ParseBool::NotBool => return Ok(EvalResult::False),
                    ParseBool::Unknown => return Ok(EvalResult::Unknown),
                };
                check_or_bind(
                    args[0],
                    Literal::typed(if !b { "true" } else { "false" }, crate::vocab::XSD_BOOLEAN),
                )?
            }
            _ => EvalResult::Unknown,
        };
        if output >= RANGE_POLL_STEP {
            poll(scratch.limits)?;
        }
        if let EvalResult::BindFirst(lit) = &result {
            // Short substrings and normalized values can retain the input capacity.
            let stored = if lit.datatype() == crate::vocab::XSD_STRING {
                capacity
            } else {
                lit.value().len().saturating_mul(2).max(16)
            };
            held.trim_to(stored.saturating_add(lit.datatype().len()));
        }
        Ok(result)
    }

    pub(super) fn range_value(
        lit: &Literal,
        s: &Scratch<'_>,
        admit_copy: impl FnOnce(usize) -> Result<(), Error>,
    ) -> Result<Option<DVal>, WorkStop> {
        let Some(value) = literal_value(lit, s)? else {
            return Ok(None);
        };
        let (text, wrap): (&str, fn(String) -> DVal) = match value {
            LiteralValue::String(text) => (text, DVal::Str),
            LiteralValue::Xml(text) => (text, DVal::Xml),
            LiteralValue::Decoded(value) => return Ok(Some(value)),
        };
        admit_copy(text.len())?;
        Ok(Some(wrap(copy_text(text, s.limits)?)))
    }

    /// Evaluates whether a concrete literal belongs to an OWL `DataRange` using the
    /// classifier's OWL 2 value-space checker (`classify::dtcheck`), including custom
    /// `DatatypeDefinition`s. Returns `Ok(None)` when membership cannot be decided
    /// (unknown datatype, ill-typed literal, `xsd:pattern`, or value beyond `MAX_DIGITS`).
    pub(super) fn eval_data_range(
        dr: &DataRange,
        lit: &Literal,
        cache: &RefCell<DataRangeCache<'_>>,
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        let mut held = Held::new(s.meter);
        if !s.spend(literal_payload(lit))? {
            return Ok(None);
        }
        held.grow(value_scratch(lit, s.limits)?, s.limits)?;
        let Some(val) =
            work_result(range_value(lit, s, |bytes| held.grow(bytes, s.limits)))?.flatten()
        else {
            return Ok(None);
        };
        eval_data_range_val(dr, &val, cache, s)
    }

    fn eval_data_range_val(
        dr: &DataRange,
        val: &DVal,
        cache: &RefCell<DataRangeCache<'_>>,
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        if !s.spend(1)? {
            return Ok(None);
        }
        let compiled = cache.borrow_mut().compile(dr, s)?;
        if let Some(rid) = compiled {
            let cache = cache.borrow();
            return work_result(cache.contains_checked(rid, val, s));
        }
        // Fallback for compound ranges containing an unsupported branch (e.g. IntersectionOf
        // with xsd:pattern or an unknown datatype): short-circuit on definite false/true.
        match dr {
            R::IntersectionOf(rs) => {
                let mut all = true;
                for r in rs {
                    match eval_data_range_val(r, val, cache, s)? {
                        Some(false) => return Ok(Some(false)),
                        Some(true) => {}
                        None => all = false,
                    }
                }
                Ok(if all { Some(true) } else { None })
            }
            R::UnionOf(rs) => {
                let mut unknown = false;
                for r in rs {
                    match eval_data_range_val(r, val, cache, s)? {
                        Some(true) => return Ok(Some(true)),
                        Some(false) => {}
                        None => unknown = true,
                    }
                }
                Ok(if unknown { None } else { Some(false) })
            }
            R::ComplementOf(inner) => Ok(eval_data_range_val(inner, val, cache, s)?.map(|b| !b)),
            _ => Ok(None),
        }
    }

    /// Converts a unary constant-compared `swrlb:*` built-in on a single data variable into
    /// an exact OWL 2 `DataRange`, ONLY when the built-in's semantics match the OWL 2 value
    /// space with no cross-family promotion ambiguity.
    ///
    /// Numeric comparisons (`lessThan`, `greaterThan`, `equal`, `notEqual`, etc. with numeric
    /// constants) and `xsd:dateTime` comparisons return `None` so Stage 4 never folds them
    /// into `owl:real` facets (which exclude `xsd:double`/`xsd:float` and would miss double
    /// entailments) or timezone-ambiguous facets; those rules either ground via functional
    /// data properties or decline cleanly.
    pub(super) fn unary_to_data_range(
        iri: &str,
        constant: &Literal,
        held: &mut Held<'_>,
        s: &Scratch<'_>,
    ) -> Result<Option<DataRange>, Error> {
        let negate = match iri.strip_prefix(SWRLB) {
            Some("equal") => false,
            Some("notEqual") => true,
            _ => return Ok(None),
        };
        if !s.spend(literal_payload(constant))? {
            return Ok(None);
        }
        let mut decoded = Held::new(s.meter);
        decoded.grow(value_scratch(constant, s.limits)?, s.limits)?;
        let is_string = match work_result(literal_value(constant, s))?.flatten() {
            Some(LiteralValue::String(_)) => true,
            Some(LiteralValue::Decoded(DVal::Bool(_))) => false,
            _ => return Ok(None),
        };
        held.grow(
            dl_reduce::btree_set_bytes::<Literal>(1)
                .saturating_add(literal_bytes(constant))
                .saturating_add(if negate { size_of::<R>() } else { 0 }),
            s.limits,
        )?;
        let constant = if is_string {
            Literal::typed(copy_text(constant.value(), s.limits)?, constant.datatype())
        } else {
            constant.clone()
        };
        let range = R::OneOf(BTreeSet::from([constant]));
        Ok(Some(if negate {
            R::ComplementOf(Box::new(range))
        } else {
            range
        }))
    }
}

type RangeMemoEntry = (DataRange, Option<Rid>);

/// Metered ranges and datatype definitions owned by [`Facts`] for exact OWL 2
/// `DataRange` membership evaluation.
struct DataRangeCache<'m> {
    ranges: Ranges,
    defs: MembershipDefs,
    memo: BTreeMap<u64, Vec<RangeMemoEntry>>,
    held: Held<'m>,
}

impl<'m> DataRangeCache<'m> {
    fn new(defs: Defs, s: &Scratch<'m>) -> Result<Self, WorkStop> {
        let mut held = Held::new(s.meter);
        let source_bytes = defs.map_bytes_poll(&mut || s.tick(1))?;
        let table_bytes = map_backing_bytes(defs.map());
        let base = source_bytes
            .saturating_add(MembershipDefs::storage_bytes(defs.map().len()))
            .saturating_add(size_of::<Ranges>())
            .saturating_add(Ranges::membership_bytes());
        held.grow(base, s.limits)?;
        let defs = MembershipDefs::from_defs(
            defs,
            |n| s.tick(n),
            |bytes| {
                // Names and ASTs move into stable entries. The source map backing
                // retires before the collision table is allocated.
                held.trim_to(base - table_bytes);
                Ok(held.grow(bytes, s.limits)?)
            },
        )?;
        Ok(Self {
            ranges: Ranges::membership(),
            defs,
            memo: BTreeMap::new(),
            held,
        })
    }

    fn contains_checked(&self, rid: Rid, val: &DVal, s: &Scratch<'_>) -> Result<bool, WorkStop> {
        let scratch = RefCell::new(Held::new(s.meter));
        let check = RangeCheck {
            work: &|n| s.tick(n),
            admit: &|bytes| Ok(scratch.borrow_mut().grow(bytes, s.limits)?),
            release: &|bytes| {
                let mut held = scratch.borrow_mut();
                let kept = held.bytes - bytes;
                held.trim_to(kept);
            },
        };
        self.ranges.contains_checked(rid, val, &check)
    }

    fn compile(&mut self, dr: &DataRange, s: &Scratch<'_>) -> Result<Option<Rid>, Error> {
        Ok(work_result(self.compile_checked(dr, s))?.flatten())
    }

    fn compile_checked(
        &mut self,
        dr: &DataRange,
        s: &Scratch<'_>,
    ) -> Result<Option<Rid>, WorkStop> {
        let before_hash = s.work.get();
        let memo_key = dtcheck::range::memo_key_checked(dr, &mut |n| s.tick(n))?;
        let hash = memo_key.hash;
        let key_work = s.work.get() - before_hash;
        let mut steps = 0;
        if let Some(entries) = self.memo.get(&hash) {
            for (key, cached) in entries {
                // Equality can spend up to another traversal of the lookup key.
                s.tick(key_work)?;
                if polled::data_range_eq_checked(dr, key, &mut steps, &|| poll(s.limits))? {
                    return Ok(*cached);
                }
            }
        }
        let before = self.ranges.bytes();
        let interrupted = RefCell::new(None);
        let native = RefCell::new(Held::new(self.held.meter));
        let work = |units| {
            s.tick(units).map_err(|error| {
                interrupted.replace(Some(error));
                DtFail::Stopped
            })
        };
        let stopped = || {
            if let Err(error) = poll(s.limits) {
                interrupted.replace(Some(WorkStop::from(error)));
                true
            } else {
                work(1).is_err()
            }
        };
        let admit_fn = |extra| native.borrow_mut().grow(extra, s.limits).is_ok();
        let release = |bytes| {
            let mut held = native.borrow_mut();
            let kept = held.bytes - bytes;
            held.trim_to(kept);
        };
        let read_literal = |lit: &Literal| {
            let result = (|| -> Result<_, WorkStop> {
                s.tick(literal_payload(lit))?;
                let bytes = builtins::value_scratch(lit, s.limits)?;
                let mut decoded = Held::new(self.held.meter);
                decoded.grow(dtval::enumeration_scratch(lit, bytes), s.limits)?;
                // XML estimation and recognition hold their own parser grant.
                // Admit the validated copy here and transfer it to native storage.
                let value = builtins::range_value(lit, s, |bytes| decoded.grow(bytes, s.limits))?;
                if let Some(value) = &value {
                    let kept = value.bytes() - size_of::<DVal>();
                    native.borrow_mut().take_from(&mut decoded, kept);
                }
                Ok(value)
            })();
            match result {
                Ok(Some(value)) => Ok(value),
                Ok(None) => Err(DtFail::Unsupported(dtval::Unsupported::IllTyped)),
                Err(error) => {
                    interrupted.replace(Some(error));
                    Err(DtFail::Stopped)
                }
            }
        };
        let build = RangeBuild::membership(&stopped, &admit_fn, &release, &read_literal, &work)
            .with_memo_key(memo_key);
        let res = self.ranges.of_membership(dr, &mut self.defs, &build);
        let after = self.ranges.bytes();
        // Every successful native allocation was admitted while earlier storage
        // was live. Keep the retained delta even when conversion stops or refuses.
        let mut native = native.into_inner();
        self.held
            .take_from(&mut native, after.saturating_sub(before));
        drop(native);
        let rid = match res {
            Ok(rid) => Some(rid),
            Err(DtFail::Unsupported(_)) => None,
            Err(DtFail::Stopped) => {
                return Err(interrupted.into_inner().unwrap_or(WorkStop::Declined));
            }
            Err(DtFail::Memory) => {
                return Err(Error::Memory {
                    limit: s.limits.max_memory.unwrap_or(usize::MAX),
                    used: s.meter.mark(),
                }
                .into());
            }
        };
        let before_key = self.held.bytes;
        if let Err(error) = self.memoize(hash, dr, rid, s) {
            self.held.trim_to(before_key);
            return Err(error);
        }
        Ok(rid)
    }

    fn memoize(
        &mut self,
        hash: u64,
        dr: &DataRange,
        rid: Option<Rid>,
        s: &Scratch<'_>,
    ) -> Result<(), WorkStop> {
        let key = s.copy_range(dr, &mut self.held)?;
        if let Some(entries) = self.memo.get_mut(&hash) {
            self.held.push(entries, (key, rid), s.limits)?;
        } else {
            let mut entries = Vec::new();
            self.held.push(&mut entries, (key, rid), s.limits)?;
            let len = self.memo.len();
            self.held.grow(
                dl_reduce::btree_map_bytes::<u64, Vec<RangeMemoEntry>>(len + 1)
                    - dl_reduce::btree_map_bytes::<u64, Vec<RangeMemoEntry>>(len),
                s.limits,
            )?;
            self.memo.insert(hash, entries);
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ rule classification ------

struct RuleSupport {
    has_ind_var: bool,
}

/// Check the same range restriction as DlSafeRule::is_dl_safe, but visit
/// each functional input once even when its producer occurs later in the body.
fn rule_support(rule: &DlSafeRule, s: &Scratch<'_>) -> Result<Option<RuleSupport>, Error> {
    let mut held = Held::new(s.meter);
    let mut individuals = BTreeSet::new();
    let mut bound = BTreeSet::new();
    let mut ready = Vec::new();
    let mut waiting = BTreeMap::new();
    let mut producers = Vec::new();
    for atom in &rule.body {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let SwrlAtom::BuiltInAtom(bi, args) = atom {
            if !builtins::is_supported(bi.as_str(), args.len()) {
                return Ok(None);
            }
            if builtins::binds_first(bi.as_str())
                && let SwrlDArg::Variable(out) = &args[0]
            {
                let mut missing = 0usize;
                for arg in &args[1..] {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if let SwrlDArg::Variable(v) = arg {
                        rollup_push(&mut waiting, v.as_str(), producers.len(), &mut held, s)?;
                        missing += 1;
                    }
                }
                if missing == 0 {
                    held.push(&mut ready, out.as_str(), s.limits)?;
                } else {
                    held.push(&mut producers, (out.as_str(), missing), s.limits)?;
                }
            }
            continue;
        }
        let (inds, data) = ordinary_args(atom);
        for a in inds.into_iter().flatten() {
            match a {
                SwrlIArg::Variable(v) => {
                    held.insert_tree(&mut individuals, v.as_str(), s.limits)?;
                }
                SwrlIArg::Individual(Individual::Anonymous(_)) => return Ok(None),
                _ => {}
            }
        }
        if let Some(SwrlDArg::Variable(v)) = data {
            held.push(&mut ready, v.as_str(), s.limits)?;
        }
    }
    while let Some(v) = ready.pop() {
        if !s.spend(1)? || individuals.contains(v) {
            return Ok(None);
        }
        if held.insert_tree(&mut bound, v, s.limits)? {
            for &i in waiting.get(v).into_iter().flatten() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let (output, missing) = &mut producers[i];
                *missing -= 1;
                if *missing == 0 {
                    held.push(&mut ready, *output, s.limits)?;
                }
            }
        }
    }
    // Include predicate-only inputs and cycles with no external seed.
    for atom in &rule.body {
        if !s.spend(1)? {
            return Ok(None);
        }
        if let SwrlAtom::BuiltInAtom(_, args) = atom {
            for arg in args {
                if !s.spend(1)?
                    || matches!(arg, SwrlDArg::Variable(v) if !bound.contains(v.as_str()))
                {
                    return Ok(None);
                }
            }
        }
    }
    for atom in &rule.head {
        if !s.spend(1)? || matches!(atom, SwrlAtom::BuiltInAtom(..)) {
            return Ok(None);
        }
        let (inds, data) = ordinary_args(atom);
        if inds.into_iter().flatten().any(|a| match a {
            SwrlIArg::Variable(v) => !individuals.contains(v.as_str()),
            SwrlIArg::Individual(i) => matches!(i, Individual::Anonymous(_)),
        }) || matches!(data, Some(SwrlDArg::Variable(v)) if !bound.contains(v.as_str()))
        {
            return Ok(None);
        }
    }
    Ok(Some(RuleSupport {
        has_ind_var: !individuals.is_empty(),
    }))
}

fn ordinary_args(atom: &SwrlAtom) -> ([Option<&SwrlIArg>; 2], Option<&SwrlDArg>) {
    match atom {
        SwrlAtom::ClassAtom(_, a) => ([Some(a), None], None),
        SwrlAtom::DataRangeAtom(_, d) => ([None, None], Some(d)),
        SwrlAtom::DataPropertyAtom(_, a, d) => ([Some(a), None], Some(d)),
        SwrlAtom::ObjectPropertyAtom(_, a, b)
        | SwrlAtom::SameIndividualAtom(a, b)
        | SwrlAtom::DifferentIndividualsAtom(a, b) => ([Some(a), Some(b)], None),
        SwrlAtom::BuiltInAtom(..) => unreachable!(),
    }
}

// ------------------------------------------------------------------ Stage 2: rolled-up upper bound ------

/// Attempts to strengthen every rule into sound pure-OWL `SubClassOf` axioms.
///
/// Finds a simple path in `edges` from `start` to `goal` via BFS, returning its directed
/// property steps together with the live reservation holding the returned `Vec` and its
/// property IRI heap bytes so ownership transfers cleanly into chain emission. Drops any
/// step using `owl:bottomObjectProperty`.
fn find_body_path<'a, 'm>(
    edges: &BTreeMap<&'a str, Vec<(ObjectPropertyExpression, &'a str)>>,
    start: &'a str,
    goal: &'a str,
    s: &Scratch<'m>,
) -> Result<Option<(Vec<ObjectPropertyExpression>, Held<'m>)>, Error> {
    if start == goal {
        return Ok(None);
    }
    let mut scratch_held = Held::new(s.meter);
    let mut queue: Vec<&'a str> = Vec::new();
    let mut visited: BTreeSet<&'a str> = BTreeSet::new();
    let mut parent: BTreeMap<&'a str, (&'a str, ObjectPropertyExpression)> = BTreeMap::new();
    scratch_held.grow(dl_reduce::btree_set_bytes::<&str>(1), s.limits)?;
    visited.insert(start);
    scratch_held.push(&mut queue, start, s.limits)?;
    let mut head = 0usize;
    let mut found = false;
    while head < queue.len() {
        if !s.spend(1)? {
            return Ok(None);
        }
        let cur = queue[head];
        head += 1;
        if let Some(nbrs) = edges.get(cur) {
            for (prop, next) in nbrs {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if prop.named().as_str() == crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY {
                    continue;
                }
                if visited.contains(next) {
                    continue;
                }
                let vlen = visited.len();
                scratch_held.grow(
                    dl_reduce::btree_set_bytes::<&str>(vlen + 1)
                        .saturating_sub(dl_reduce::btree_set_bytes::<&str>(vlen)),
                    s.limits,
                )?;
                visited.insert(next);
                let plen = parent.len();
                scratch_held.grow(
                    dl_reduce::btree_map_bytes::<&str, (&str, ObjectPropertyExpression)>(plen + 1)
                        .saturating_sub(dl_reduce::btree_map_bytes::<
                            &str,
                            (&str, ObjectPropertyExpression),
                        >(plen))
                        .saturating_add(prop.named().as_str().len()),
                    s.limits,
                )?;
                parent.insert(next, (cur, prop.clone()));
                if *next == goal {
                    found = true;
                    break;
                }
                scratch_held.push(&mut queue, next, s.limits)?;
            }
        }
        if found {
            break;
        }
    }
    if !found {
        return Ok(None);
    }
    let mut path_held = Held::new(s.meter);
    let mut path: Vec<ObjectPropertyExpression> = Vec::new();
    let mut cur = goal;
    while cur != start {
        if !s.spend(1)? {
            return Ok(None);
        }
        let Some((prev, prop)) = parent.remove(cur) else {
            return Ok(None);
        };
        path_held.grow(prop.named().as_str().len(), s.limits)?;
        path_held.push(&mut path, prop, s.limits)?;
        cur = prev;
    }
    path.reverse();
    drop((queue, visited, parent, scratch_held));
    Ok(Some((path, path_held)))
}

/// Normalizes a chain `chain ⊑ head_p` so the superproperty is a named object property,
/// reversing and inverting the chain in place (without cloning step IRIs) when `head_p`
/// is an inverse property. Admits the cloned head IRI and any temporary buffer through
/// `held` before allocation. Returns `Ok(None)` if any property in the chain or head is
/// `owl:bottomObjectProperty`.
fn normalize_chain_for_head(
    chain: Vec<ObjectPropertyExpression>,
    head_p: &ObjectPropertyExpression,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<ObjectPropertyExpression>, ObjectPropertyExpression)>, Error> {
    if chain.is_empty()
        || head_p.named().as_str() == crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY
        || chain
            .iter()
            .any(|p| p.named().as_str() == crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY)
    {
        return Ok(None);
    }
    match head_p {
        ObjectPropertyExpression::Property(p) => {
            held.grow(p.as_str().len(), s.limits)?;
            Ok(Some((chain, ObjectPropertyExpression::Property(p.clone()))))
        }
        ObjectPropertyExpression::InverseOf(p) => {
            held.grow(
                p.as_str().len().saturating_add(
                    chain
                        .len()
                        .saturating_mul(size_of::<ObjectPropertyExpression>()),
                ),
                s.limits,
            )?;
            let rev = chain
                .into_iter()
                .rev()
                .map(|e| match e {
                    ObjectPropertyExpression::Property(inner) => {
                        ObjectPropertyExpression::InverseOf(inner)
                    }
                    ObjectPropertyExpression::InverseOf(inner) => {
                        ObjectPropertyExpression::Property(inner)
                    }
                })
                .collect();
            Ok(Some((rev, ObjectPropertyExpression::Property(p.clone()))))
        }
    }
}

/// Builds `SubObjectPropertyOf(chain, sup)` (or `G ∘ p_1 ∘ G ∘ … ∘ G ∘ p_k ∘ G ⊑ sup`
/// when `guard_prop` is `Some(G)`), admitting all allocations before cloning.
fn emit_chain_axiom(
    chain: Vec<ObjectPropertyExpression>,
    sup: ObjectPropertyExpression,
    guard_prop: Option<&ObjectProperty>,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<Option<K>, Error> {
    let before = held.bytes;
    let ax = if let Some(gp) = guard_prop {
        let len = chain.len().saturating_mul(2).saturating_add(1);
        let vec_bytes = len.saturating_mul(size_of::<ObjectPropertyExpression>());
        let g_str_bytes = (chain.len().saturating_add(2)).saturating_mul(gp.as_str().len());
        held.grow(vec_bytes.saturating_add(g_str_bytes), s.limits)?;
        let g = ObjectPropertyExpression::Property(gp.clone());
        let mut guarded = Vec::with_capacity(len);
        guarded.push(g.clone());
        for step in chain {
            if !s.spend(1)? {
                return Ok(None);
            }
            guarded.push(step);
            guarded.push(g.clone());
        }
        K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(guarded), sup)
    } else if chain.len() == 1 {
        let step = chain.into_iter().next().expect("len == 1");
        K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(step), sup)
    } else {
        K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(chain), sup)
    };
    let target = before.saturating_add(dl_reduce::axiom_retained_heap_bytes(&ax));
    if target > held.bytes {
        held.grow(target - held.bytes, s.limits)?;
    } else {
        held.trim_to(target);
    }
    Ok(Some(ax))
}

/// Appends `ObjectPropertyAssertion(guard_prop, i, i)` for every original named individual `i`,
/// admitting each assertion's heap bytes before cloning the property and individual IRIs.
fn emit_guard_loops(
    individuals: &[NamedIndividual],
    guard_prop: &ObjectProperty,
    out: &mut Vec<K>,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    for ind in individuals {
        if !s.spend(1)? {
            return Ok(false);
        }
        let est = guard_prop
            .as_str()
            .len()
            .saturating_add(ind.as_str().len().saturating_mul(2));
        held.grow(est, s.limits)?;
        let ax = K::ObjectPropertyAssertion(
            ObjectPropertyExpression::Property(guard_prop.clone()),
            Individual::Named(ind.clone()),
            Individual::Named(ind.clone()),
        );
        let actual = dl_reduce::axiom_retained_heap_bytes(&ax);
        if actual > est {
            held.grow(actual - est, s.limits)?;
        } else if actual < est {
            held.trim_to(held.bytes - (est - actual));
        }
        held.push(out, ax, s.limits)?;
    }
    Ok(true)
}

#[derive(Clone, Copy)]
struct CePol {
    pos: bool,
    neg: bool,
}

impl CePol {
    const POS: Self = Self {
        pos: true,
        neg: false,
    };
    const NEG: Self = Self {
        pos: false,
        neg: true,
    };
    const BOTH: Self = Self {
        pos: true,
        neg: true,
    };

    fn flip(self) -> Self {
        Self {
            pos: self.neg,
            neg: self.pos,
        }
    }
}

/// Whether `ce` reduces to `TOP` under Horn's negative normalization (`horn.rs::neg`).
/// Matches `owl:Thing`, `ObjectMinCardinality(0, ..)`, `DataMinCardinality(0, ..)`,
/// `ObjectUnionOf` containing any top-equivalent operand, `ObjectIntersectionOf` whose
/// operands are all top-equivalent, and `ObjectComplementOf` of any bottom-equivalent
/// expression.
fn is_horn_top_filler(ce: &C) -> bool {
    fn top_rec(ce: &C, depth: usize) -> bool {
        if depth > 256 {
            return true;
        }
        let d = depth + 1;
        match ce {
            C::Class(c) => c.as_str() == crate::vocab::OWL_THING,
            C::ObjectMinCardinality(0, ..) | C::DataMinCardinality(0, ..) => true,
            C::ObjectUnionOf(cs) => cs.iter().any(|c| top_rec(c, d)),
            C::ObjectIntersectionOf(cs) => cs.iter().all(|c| top_rec(c, d)),
            C::ObjectComplementOf(inner) => bottom_rec(inner, d),
            _ => false,
        }
    }
    fn bottom_rec(ce: &C, depth: usize) -> bool {
        if depth > 256 {
            return true;
        }
        let d = depth + 1;
        match ce {
            C::Class(c) => c.as_str() == crate::vocab::OWL_NOTHING,
            C::ObjectUnionOf(cs) => cs.iter().all(|c| bottom_rec(c, d)),
            C::ObjectIntersectionOf(cs) => cs.iter().any(|c| bottom_rec(c, d)),
            C::ObjectComplementOf(inner) => top_rec(inner, d),
            C::ObjectSomeValuesFrom(_, f) => bottom_rec(f, d),
            C::ObjectMinCardinality(n, _, Some(f)) => *n >= 1 && bottom_rec(f, d),
            _ => false,
        }
    }
    top_rec(ce, 0)
}

/// Whether `rhs` stays strictly on the right-hand side during Horn normalization so a
/// bare `∃r.⊤ ⊑ rhs` or `ObjectPropertyDomain(r, rhs)` is rewritten by `horn.rs:4417`'s
/// domain-to-range rule rather than conjoined with negated RHS parts on the LHS.
fn is_bare_domain_rhs(rhs: &C) -> bool {
    match rhs {
        C::Class(_)
        | C::ObjectSomeValuesFrom(..)
        | C::ObjectAllValuesFrom(..)
        | C::ObjectHasValue(..)
        | C::ObjectHasSelf(..)
        | C::ObjectMinCardinality(..)
        | C::DataSomeValuesFrom(..)
        | C::DataAllValuesFrom(..)
        | C::DataHasValue(..)
        | C::DataMinCardinality(..) => true,
        C::ObjectIntersectionOf(cs) => cs.iter().all(is_bare_domain_rhs),
        C::ObjectComplementOf(_)
        | C::ObjectUnionOf(_)
        | C::ObjectOneOf(_)
        | C::ObjectMaxCardinality(..)
        | C::ObjectExactCardinality(..)
        | C::DataMaxCardinality(..)
        | C::DataExactCardinality(..) => false,
    }
}

/// Validates that emitting `extra_axioms` alongside `owl_rows` respects every OWL 2 DL
/// global restriction and Horn soundness precondition required to trust path-rule
/// compilation/certification:
///
/// 1. **SROIQ regularity**: the combined role hierarchy (including inverses, equivalences,
///    transitivity, and all unguarded/guarded property chains) must admit a strict partial
///    order on `(role, inv(role))` equivalence classes. This rejects e.g. guarded recursive
///    chains `G ∘ r ∘ G ∘ q ∘ G ⊑ r` where `r` appears in the interior.
/// 2. **Simple-role restrictions**: no role that is non-simple in the combined hierarchy
///    may appear in `ObjectHasSelf`, `ObjectMin/Max/ExactCardinality`,
///    `FunctionalObjectProperty`, `InverseFunctionalObjectProperty`,
///    `IrreflexiveObjectProperty`, `AsymmetricObjectProperty`, or `DisjointObjectProperties`.
/// 3. **Nested negative `∃r.⊤` / `≥1 r.⊤` soundness**: Horn normalization skips negative
///    `∃r.⊤` in `horn.rs:4215` and `index.rs:6165` excludes them from chain-selection seeds,
///    rewriting only bare domain inclusions. If any non-simple role reachable from a
///    generated chain head (via inverses, super-roles, or further chains) is read by a
///    non-bare negative `ObjectSomeValuesFrom(r, ⊤)` or `ObjectMinCardinality(1, r, ⊤)`,
///    path certification must decline and fall through to Stage 4b grounding.
fn path_axioms_sound_for_owl2_dl<'a>(
    owl_rows: &[&'a K],
    extra_axioms: &'a [K],
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let has_emitted_role = extra_axioms
        .iter()
        .any(|ax| matches!(ax, K::SubObjectPropertyOf(..)));
    if !has_emitted_role {
        return Ok(true);
    }

    let mut held = Held::new(s.meter);
    let mut name_to_id: BTreeMap<&'a str, u32> = BTreeMap::new();
    let mut next_prop_id = 0u32;

    let intern_prop = |name: &'a str,
                       name_to_id: &mut BTreeMap<&'a str, u32>,
                       next_prop_id: &mut u32,
                       held: &mut Held<'_>|
     -> Result<u32, Error> {
        if let Some(&id) = name_to_id.get(name) {
            return Ok(id);
        }
        let len = name_to_id.len();
        let bytes = dl_reduce::btree_map_bytes::<&str, u32>(len + 1)
            .saturating_sub(dl_reduce::btree_map_bytes::<&str, u32>(len));
        held.grow(bytes, s.limits)?;
        let id = *next_prop_id;
        *next_prop_id += 1;
        name_to_id.insert(name, id);
        Ok(id)
    };

    let intern_ope = |ope: &'a ObjectPropertyExpression,
                      name_to_id: &mut BTreeMap<&'a str, u32>,
                      next_prop_id: &mut u32,
                      held: &mut Held<'_>|
     -> Result<u32, Error> {
        let base = intern_prop(ope.named().as_str(), name_to_id, next_prop_id, held)?;
        Ok(match ope {
            ObjectPropertyExpression::Property(_) => base * 2,
            ObjectPropertyExpression::InverseOf(_) => base * 2 + 1,
        })
    };

    let mut raw_subs: Vec<(u32, u32)> = Vec::new();
    let mut raw_chains: Vec<(Vec<u32>, u32)> = Vec::new();
    let mut emitted_heads: Vec<u32> = Vec::new();

    for (from_extra, ax) in owl_rows
        .iter()
        .copied()
        .map(|k| (false, k))
        .chain(extra_axioms.iter().map(|k| (true, k)))
    {
        if !s.spend(1)? {
            return Ok(false);
        }
        match ax {
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(sub), sup) => {
                let a = intern_ope(sub, &mut name_to_id, &mut next_prop_id, &mut held)?;
                let b = intern_ope(sup, &mut name_to_id, &mut next_prop_id, &mut held)?;
                held.push(&mut raw_subs, (a, b), s.limits)?;
                held.push(&mut raw_subs, (a ^ 1, b ^ 1), s.limits)?;
                if from_extra {
                    held.push(&mut emitted_heads, b, s.limits)?;
                    held.push(&mut emitted_heads, b ^ 1, s.limits)?;
                }
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ops), sup) => {
                if ops.is_empty() {
                    return Ok(false);
                }
                let b = intern_ope(sup, &mut name_to_id, &mut next_prop_id, &mut held)?;
                if ops.len() == 1 {
                    let a = intern_ope(&ops[0], &mut name_to_id, &mut next_prop_id, &mut held)?;
                    held.push(&mut raw_subs, (a, b), s.limits)?;
                    held.push(&mut raw_subs, (a ^ 1, b ^ 1), s.limits)?;
                } else {
                    let mut fwd = Vec::new();
                    for op in ops {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        let r = intern_ope(op, &mut name_to_id, &mut next_prop_id, &mut held)?;
                        held.push(&mut fwd, r, s.limits)?;
                    }
                    let mut rev = Vec::new();
                    for &r in fwd.iter().rev() {
                        held.push(&mut rev, r ^ 1, s.limits)?;
                    }
                    held.push(&mut raw_chains, (fwd, b), s.limits)?;
                    held.push(&mut raw_chains, (rev, b ^ 1), s.limits)?;
                }
                if from_extra {
                    held.push(&mut emitted_heads, b, s.limits)?;
                    held.push(&mut emitted_heads, b ^ 1, s.limits)?;
                }
            }
            K::EquivalentObjectProperties(ps) if ps.len() >= 2 => {
                let mut iter = ps.iter();
                let first = intern_ope(
                    iter.next().expect("len >= 2"),
                    &mut name_to_id,
                    &mut next_prop_id,
                    &mut held,
                )?;
                let mut prev = first;
                for p in iter {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    let cur = intern_ope(p, &mut name_to_id, &mut next_prop_id, &mut held)?;
                    held.push(&mut raw_subs, (prev, cur), s.limits)?;
                    held.push(&mut raw_subs, (prev ^ 1, cur ^ 1), s.limits)?;
                    prev = cur;
                }
                held.push(&mut raw_subs, (prev, first), s.limits)?;
                held.push(&mut raw_subs, (prev ^ 1, first ^ 1), s.limits)?;
            }
            K::InverseObjectProperties(a, b) => {
                let ra = intern_ope(a, &mut name_to_id, &mut next_prop_id, &mut held)?;
                let rb = intern_ope(b, &mut name_to_id, &mut next_prop_id, &mut held)?;
                held.push(&mut raw_subs, (ra, rb ^ 1), s.limits)?;
                held.push(&mut raw_subs, (rb ^ 1, ra), s.limits)?;
                held.push(&mut raw_subs, (ra ^ 1, rb), s.limits)?;
                held.push(&mut raw_subs, (rb, ra ^ 1), s.limits)?;
            }
            K::SymmetricObjectProperty(p) => {
                let r = intern_ope(p, &mut name_to_id, &mut next_prop_id, &mut held)?;
                held.push(&mut raw_subs, (r, r ^ 1), s.limits)?;
                held.push(&mut raw_subs, (r ^ 1, r), s.limits)?;
            }
            K::TransitiveObjectProperty(p) => {
                let r = intern_ope(p, &mut name_to_id, &mut next_prop_id, &mut held)?;
                let mut fwd = Vec::new();
                held.push(&mut fwd, r, s.limits)?;
                held.push(&mut fwd, r, s.limits)?;
                let mut rev = Vec::new();
                held.push(&mut rev, r ^ 1, s.limits)?;
                held.push(&mut rev, r ^ 1, s.limits)?;
                held.push(&mut raw_chains, (fwd, r), s.limits)?;
                held.push(&mut raw_chains, (rev, r ^ 1), s.limits)?;
            }
            _ => {}
        }
    }
    if let Some(&top_id) = name_to_id.get(crate::vocab::OWL_TOP_OBJECT_PROPERTY) {
        let t = top_id * 2;
        held.push(&mut raw_subs, (t, t ^ 1), s.limits)?;
        held.push(&mut raw_subs, (t ^ 1, t), s.limits)?;
    }

    let n_roles = (next_prop_id as usize).saturating_mul(2);
    if n_roles == 0 {
        return Ok(true);
    }

    // Build adjacency list and transitive closure `sup[r]`.
    held.grow(n_roles.saturating_mul(size_of::<Vec<u32>>()), s.limits)?;
    let mut direct: Vec<Vec<u32>> = vec![Vec::new(); n_roles];
    for &(a, b) in &raw_subs {
        if !s.spend(1)? {
            return Ok(false);
        }
        held.push(&mut direct[a as usize], b, s.limits)?;
    }
    drop(raw_subs);

    held.grow(
        n_roles.saturating_mul(size_of::<Vec<u32>>() + size_of::<u32>() * 2),
        s.limits,
    )?;
    let mut sup: Vec<Vec<u32>> = vec![Vec::new(); n_roles];
    let mut seen_mark: Vec<u32> = vec![u32::MAX; n_roles];
    let mut dfs: Vec<u32> = Vec::with_capacity(n_roles);
    for r in 0..n_roles as u32 {
        seen_mark[r as usize] = r;
        dfs.clear();
        dfs.push(r);
        while let Some(u) = dfs.pop() {
            if !s.spend(1)? {
                return Ok(false);
            }
            held.push(&mut sup[r as usize], u, s.limits)?;
            for &v in &direct[u as usize] {
                if !s.spend(1)? {
                    return Ok(false);
                }
                if seen_mark[v as usize] != r {
                    seen_mark[v as usize] = r;
                    dfs.push(v);
                }
            }
        }
        sup[r as usize].sort_unstable();
    }
    drop((direct, seen_mark, dfs));

    let sub = |a: u32, b: u32| -> bool { a == b || sup[a as usize].binary_search(&b).is_ok() };

    // Mark every role that is non-simple in the combined hierarchy.
    held.grow(n_roles, s.limits)?;
    let mut non_simple = vec![false; n_roles];
    for (_, t) in &raw_chains {
        if !s.spend(1)? {
            return Ok(false);
        }
        for &sup_r in &sup[*t as usize] {
            if !s.spend(1)? {
                return Ok(false);
            }
            non_simple[sup_r as usize] = true;
            non_simple[(sup_r ^ 1) as usize] = true;
        }
    }

    // Check SROIQ regularity over `(role, inv(role))` equivalence classes.
    held.grow(n_roles.saturating_mul(size_of::<u32>()), s.limits)?;
    let mut cls = vec![0u32; n_roles];
    for r in 0..n_roles as u32 {
        if !s.spend(1)? {
            return Ok(false);
        }
        let mut canon = r.min(r ^ 1);
        for &x in &sup[r as usize] {
            if !s.spend(1)? {
                return Ok(false);
            }
            if sub(x, r) {
                canon = canon.min(x);
                break;
            }
        }
        for &x in &sup[(r ^ 1) as usize] {
            if !s.spend(1)? {
                return Ok(false);
            }
            if sub(x, r ^ 1) {
                canon = canon.min(x);
                break;
            }
        }
        cls[r as usize] = canon;
    }

    held.grow(n_roles.saturating_mul(size_of::<Vec<u32>>()), s.limits)?;
    let mut deps: Vec<Vec<u32>> = vec![Vec::new(); n_roles];
    for r in 0..n_roles as u32 {
        let cr = cls[r as usize];
        for &sup_r in &sup[r as usize] {
            if !s.spend(1)? {
                return Ok(false);
            }
            let cs = cls[sup_r as usize];
            if cr != cs {
                let row = &mut deps[cs as usize];
                if !row.contains(&cr) {
                    held.push(row, cr, s.limits)?;
                }
            }
        }
    }
    for (ops, t) in &raw_chains {
        if !s.spend(1)? {
            return Ok(false);
        }
        let len = ops.len();
        let rt = cls[*t as usize];
        // OWL 2 DL regularity requires syntactic equality (`step == head`) for endpoint
        // recursion: `s ∘ q ⊑ r` with `s ≡ r` and `s != r` is irregular because `r ⊑ s`
        // prevents ordering `s < r`.
        let first = ops[0] == *t;
        let last = ops[len - 1] == *t;
        let mid = match (first, last) {
            (true, true) if len == 2 => continue,
            (true, true) => return Ok(false),
            (true, false) => &ops[1..],
            (false, true) => &ops[..len - 1],
            (false, false) => &ops[..],
        };
        for &op in mid {
            if !s.spend(1)? {
                return Ok(false);
            }
            let rop = cls[op as usize];
            if rop == rt {
                return Ok(false);
            }
            let row = &mut deps[rt as usize];
            if !row.contains(&rop) {
                held.push(row, rop, s.limits)?;
            }
        }
    }

    // Iterative 3-color cycle detection on `deps`.
    held.grow(
        n_roles.saturating_add(n_roles.saturating_mul(size_of::<(u32, usize)>())),
        s.limits,
    )?;
    let mut color = vec![0u8; n_roles];
    let mut cycle_stack: Vec<(u32, usize)> = Vec::with_capacity(n_roles);
    for start in 0..n_roles as u32 {
        if cls[start as usize] != start || color[start as usize] != 0 {
            continue;
        }
        color[start as usize] = 1;
        cycle_stack.clear();
        cycle_stack.push((start, 0));
        while let Some((u, idx)) = cycle_stack.last_mut() {
            if !s.spend(1)? {
                return Ok(false);
            }
            let u = *u;
            if *idx < deps[u as usize].len() {
                let v = deps[u as usize][*idx];
                *idx += 1;
                match color[v as usize] {
                    1 => return Ok(false),
                    0 => {
                        color[v as usize] = 1;
                        cycle_stack.push((v, 0));
                    }
                    _ => {}
                }
            } else {
                color[u as usize] = 2;
                cycle_stack.pop();
            }
        }
    }
    drop((deps, color, cycle_stack, cls));

    // Compute `chain_affected`: every non-simple role reachable from any emitted chain head
    // via inverses, super-roles, or further chains in the combined ontology.
    held.grow(
        n_roles.saturating_add(n_roles.saturating_mul(size_of::<u32>())),
        s.limits,
    )?;
    let mut affected = vec![false; n_roles];
    let mut queue: Vec<u32> = Vec::with_capacity(n_roles);
    for &h in &emitted_heads {
        if !affected[h as usize] {
            affected[h as usize] = true;
            queue.push(h);
        }
    }
    // Reverse index from chain body operand -> chain head for O(E) propagation across chains.
    held.grow(n_roles.saturating_mul(size_of::<Vec<u32>>()), s.limits)?;
    let mut chain_consumers: Vec<Vec<u32>> = vec![Vec::new(); n_roles];
    for (ops, t) in &raw_chains {
        for &op in ops {
            if !s.spend(1)? {
                return Ok(false);
            }
            held.push(&mut chain_consumers[op as usize], *t, s.limits)?;
        }
    }
    while let Some(r) = queue.pop() {
        if !s.spend(1)? {
            return Ok(false);
        }
        for &sup_r in &sup[r as usize] {
            if !s.spend(1)? {
                return Ok(false);
            }
            if !affected[sup_r as usize] {
                affected[sup_r as usize] = true;
                queue.push(sup_r);
            }
            if !affected[(sup_r ^ 1) as usize] {
                affected[(sup_r ^ 1) as usize] = true;
                queue.push(sup_r ^ 1);
            }
        }
        for &head_r in &chain_consumers[r as usize] {
            if !s.spend(1)? {
                return Ok(false);
            }
            if !affected[head_r as usize] {
                affected[head_r as usize] = true;
                queue.push(head_r);
            }
            if !affected[(head_r ^ 1) as usize] {
                affected[(head_r ^ 1) as usize] = true;
                queue.push(head_r ^ 1);
            }
        }
    }
    for r in 0..n_roles {
        affected[r] &= non_simple[r];
    }
    drop((queue, chain_consumers, raw_chains, sup, emitted_heads));

    let role_id = |ope: &ObjectPropertyExpression| -> Option<u32> {
        let base = *name_to_id.get(ope.named().as_str())?;
        Some(match ope {
            ObjectPropertyExpression::Property(_) => base * 2,
            ObjectPropertyExpression::InverseOf(_) => base * 2 + 1,
        })
    };
    let is_non_simple = |ope: &ObjectPropertyExpression| -> bool {
        role_id(ope).is_some_and(|r| non_simple[r as usize])
    };
    let is_chain_affected = |ope: &ObjectPropertyExpression| -> bool {
        role_id(ope).is_some_and(|r| affected[r as usize])
    };

    // Scan every axiom and class expression (iteratively) for simple-role violations
    // and non-bare negative `∃r.⊤` / `≥1 r.⊤` on `chain_affected` roles.
    let mut ce_stack: Vec<(&C, CePol, bool)> = Vec::new();
    for ax in owl_rows.iter().copied().chain(extra_axioms.iter()) {
        if !s.spend(1)? {
            return Ok(false);
        }
        match ax {
            K::FunctionalObjectProperty(p)
            | K::InverseFunctionalObjectProperty(p)
            | K::IrreflexiveObjectProperty(p)
            | K::AsymmetricObjectProperty(p) => {
                if is_non_simple(p) {
                    return Ok(false);
                }
            }
            K::DisjointObjectProperties(ps) => {
                if ps.iter().any(is_non_simple) {
                    return Ok(false);
                }
            }
            K::SubClassOf(sub_ce, sup_ce) => {
                held.push(
                    &mut ce_stack,
                    (sub_ce, CePol::NEG, is_bare_domain_rhs(sup_ce)),
                    s.limits,
                )?;
                held.push(&mut ce_stack, (sup_ce, CePol::POS, false), s.limits)?;
            }
            K::ObjectPropertyDomain(p, sup_ce) => {
                if !is_bare_domain_rhs(sup_ce) && is_chain_affected(p) {
                    return Ok(false);
                }
                held.push(&mut ce_stack, (sup_ce, CePol::POS, false), s.limits)?;
            }
            K::ObjectPropertyRange(_, sup_ce)
            | K::DataPropertyDomain(_, sup_ce)
            | K::ClassAssertion(sup_ce, _) => {
                held.push(&mut ce_stack, (sup_ce, CePol::POS, false), s.limits)?;
            }
            K::EquivalentClasses(cs) => {
                let non_bare_count = cs.iter().filter(|c| !is_bare_domain_rhs(c)).count();
                for c in cs {
                    let others_bare = if is_bare_domain_rhs(c) {
                        non_bare_count == 0
                    } else {
                        non_bare_count == 1
                    };
                    held.push(&mut ce_stack, (c, CePol::BOTH, others_bare), s.limits)?;
                }
            }
            K::DisjointClasses(cs) => {
                for c in cs {
                    held.push(&mut ce_stack, (c, CePol::NEG, false), s.limits)?;
                }
            }
            K::DisjointUnion(_, cs) => {
                for c in cs {
                    held.push(&mut ce_stack, (c, CePol::BOTH, false), s.limits)?;
                }
            }
            K::HasKey(c, _, _) => {
                held.push(&mut ce_stack, (c, CePol::NEG, false), s.limits)?;
            }
            _ => {}
        }

        while let Some((ce, pol, bare)) = ce_stack.pop() {
            if !s.spend(1)? {
                return Ok(false);
            }
            match ce {
                C::ObjectHasSelf(p) => {
                    if is_non_simple(p) {
                        return Ok(false);
                    }
                }
                C::ObjectSomeValuesFrom(p, f) => {
                    if pol.neg && !bare && is_horn_top_filler(f) && is_chain_affected(p) {
                        return Ok(false);
                    }
                    held.push(&mut ce_stack, (f, pol, false), s.limits)?;
                }
                C::ObjectMinCardinality(n, p, opt_f) => {
                    if is_non_simple(p) {
                        return Ok(false);
                    }
                    if *n == 1
                        && pol.neg
                        && !bare
                        && opt_f.as_deref().is_none_or(is_horn_top_filler)
                        && is_chain_affected(p)
                    {
                        return Ok(false);
                    }
                    if let Some(f) = opt_f {
                        held.push(&mut ce_stack, (f, pol, false), s.limits)?;
                    }
                }
                C::ObjectMaxCardinality(n, p, opt_f) => {
                    if is_non_simple(p) {
                        return Ok(false);
                    }
                    if *n == 0
                        && pol.pos
                        && opt_f.as_deref().is_none_or(is_horn_top_filler)
                        && is_chain_affected(p)
                    {
                        return Ok(false);
                    }
                    if let Some(f) = opt_f {
                        held.push(&mut ce_stack, (f, pol.flip(), false), s.limits)?;
                    }
                }
                C::ObjectExactCardinality(n, p, opt_f) => {
                    if is_non_simple(p) {
                        return Ok(false);
                    }
                    if *n == 1
                        && pol.neg
                        && !bare
                        && opt_f.as_deref().is_none_or(is_horn_top_filler)
                        && is_chain_affected(p)
                    {
                        return Ok(false);
                    }
                    if let Some(f) = opt_f {
                        held.push(&mut ce_stack, (f, CePol::BOTH, false), s.limits)?;
                    }
                }
                C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                    for child in cs {
                        held.push(&mut ce_stack, (child, pol, false), s.limits)?;
                    }
                }
                C::ObjectComplementOf(inner) => {
                    held.push(&mut ce_stack, (inner, pol.flip(), false), s.limits)?;
                }
                C::ObjectAllValuesFrom(_, f) => {
                    held.push(&mut ce_stack, (f, pol, false), s.limits)?;
                }
                _ => {}
            }
        }
    }
    Ok(true)
}

/// Encodes a set of strictly path-shaped DL-safe SWRL rules into an exact, conservative
/// OWL 2 DL property-chain representation using a fresh named-guard property `guard_prop`:
/// every original named individual gets a `guard_prop` self-loop, and each rule
/// `p_1(v_0, v_1) ∧ … ∧ p_k(v_{k-1}, v_k) → head(v_0, v_k)` becomes
/// `guard_prop ∘ p_1 ∘ guard_prop ∘ … ∘ guard_prop ∘ p_k ∘ guard_prop ⊑ head`.
///
/// Returns `Ok(None)` if any rule is not strictly path-shaped (e.g., has extra body
/// conjuncts, branches, cycles, data/built-in atoms, or non-endpoint heads).
fn encode_exact_path_rules<'m>(
    rules: &[&DlSafeRule],
    individuals: &[NamedIndividual],
    guard_prop: &ObjectProperty,
    s: &Scratch<'m>,
) -> Result<Option<(Vec<K>, Held<'m>)>, Error> {
    if rules.is_empty() || individuals.is_empty() {
        return Ok(None);
    }
    let mut held = Held::new(s.meter);
    let mut out = Vec::new();
    for rule in rules {
        if !s.spend(1)? {
            return Ok(None);
        }
        if rule.body.is_empty() || rule.head.is_empty() {
            return Ok(None);
        }
        let mut adj_held = Held::new(s.meter);
        let mut adj: BTreeMap<&str, Vec<(ObjectPropertyExpression, &str)>> = BTreeMap::new();
        for atom in &rule.body {
            if !s.spend(1)? {
                return Ok(None);
            }
            let SwrlAtom::ObjectPropertyAtom(p, SwrlIArg::Variable(u), SwrlIArg::Variable(v)) =
                atom
            else {
                return Ok(None);
            };
            if u == v || p.named().as_str() == crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY {
                return Ok(None);
            }
            adj_held.grow(p.named().as_str().len().saturating_mul(2), s.limits)?;
            rollup_push(
                &mut adj,
                u.as_str(),
                (p.clone(), v.as_str()),
                &mut adj_held,
                s,
            )?;
            rollup_push(
                &mut adj,
                v.as_str(),
                (p.inverse(), u.as_str()),
                &mut adj_held,
                s,
            )?;
        }
        let edge_count = rule.body.len();
        // A graph with `edge_count` edges is a single simple path iff it has `edge_count + 1`
        // vertices, every vertex has degree 1 or 2, exactly two vertices have degree 1, and a
        // walk from one endpoint visits all `edge_count + 1` vertices.
        if adj.len() != edge_count + 1 {
            return Ok(None);
        }
        let mut endpoints: [&str; 2] = ["", ""];
        let mut ep_count = 0usize;
        for (&var, nbrs) in &adj {
            if !s.spend(1)? {
                return Ok(None);
            }
            match nbrs.len() {
                1 => {
                    if ep_count >= 2 {
                        return Ok(None);
                    }
                    endpoints[ep_count] = var;
                    ep_count += 1;
                }
                2 => {}
                _ => return Ok(None),
            }
        }
        if ep_count != 2 {
            return Ok(None);
        }
        let ep0 = endpoints[0];
        let ep1 = endpoints[1];
        let mut forward: Vec<ObjectPropertyExpression> = Vec::new();
        let mut prev: Option<&str> = None;
        let mut cur = ep0;
        let mut visited_count = 1usize;
        for _ in 0..edge_count {
            if !s.spend(1)? {
                return Ok(None);
            }
            let Some(nbrs) = adj.get(cur) else {
                return Ok(None);
            };
            let next_edge = nbrs.iter().find(|(_, nxt)| Some(*nxt) != prev);
            let Some((prop, nxt)) = next_edge else {
                return Ok(None);
            };
            adj_held.grow(prop.named().as_str().len(), s.limits)?;
            adj_held.push(&mut forward, prop.clone(), s.limits)?;
            prev = Some(cur);
            cur = *nxt;
            visited_count += 1;
        }
        if visited_count != edge_count + 1 || cur != ep1 {
            return Ok(None);
        }

        for head_atom in &rule.head {
            if !s.spend(1)? {
                return Ok(None);
            }
            let SwrlAtom::ObjectPropertyAtom(head_p, SwrlIArg::Variable(a), SwrlIArg::Variable(b)) =
                head_atom
            else {
                return Ok(None);
            };
            let before = held.bytes;
            let chain_bytes = forward
                .iter()
                .map(|p| {
                    size_of::<ObjectPropertyExpression>().saturating_add(p.named().as_str().len())
                })
                .sum::<usize>();
            held.grow(chain_bytes, s.limits)?;
            let raw_chain = if a.as_str() == ep0 && b.as_str() == ep1 {
                forward.clone()
            } else if a.as_str() == ep1 && b.as_str() == ep0 {
                forward.iter().rev().map(|e| e.inverse()).collect()
            } else {
                return Ok(None);
            };
            let Some((chain, sup)) = normalize_chain_for_head(raw_chain, head_p, &mut held, s)?
            else {
                return Ok(None);
            };
            let Some(ax) = emit_chain_axiom(chain, sup, Some(guard_prop), &mut held, s)? else {
                return Ok(None);
            };
            let kept = before.saturating_add(dl_reduce::axiom_retained_heap_bytes(&ax));
            if kept > held.bytes {
                held.grow(kept - held.bytes, s.limits)?;
            } else {
                held.trim_to(kept);
            }
            held.push(&mut out, ax, s.limits)?;
        }
        drop((forward, adj, adj_held));
    }
    if !emit_guard_loops(individuals, guard_prop, &mut out, &mut held, s)? {
        return Ok(None);
    }
    Ok(Some((out, held)))
}

/// Every model of the returned axioms satisfies every input rule (dropping cyclic edges,
/// built-ins, or inequality atoms strictly strengthens the implication). When `guard` is
/// `Some(inds)`, the root of each unary inclusion is intersected with `ObjectOneOf(inds)`
/// and any path-shaped binary head is guarded with `guard_prop` self-loops on `inds` so
/// unnamed existential witnesses do not fire the upper bound.
fn rollup_rules<'m>(
    rules: &[&DlSafeRule],
    guard: Option<&[NamedIndividual]>,
    s: &Scratch<'m>,
) -> Result<Option<(Vec<K>, Held<'m>)>, Error> {
    rollup_rules_with_guard(rules, guard, None, s)
}

fn rollup_rules_with_guard<'m>(
    rules: &[&DlSafeRule],
    guard: Option<&[NamedIndividual]>,
    guard_prop: Option<&ObjectProperty>,
    s: &Scratch<'m>,
) -> Result<Option<(Vec<K>, Held<'m>)>, Error> {
    let mut guard_held = Held::new(s.meter);
    let guard_ce = if let Some(inds) = guard {
        guard_held.grow(
            dl_reduce::btree_set_bytes::<Individual>(inds.len()),
            s.limits,
        )?;
        let mut members = BTreeSet::new();
        for ind in inds {
            if !s.spend(1)? {
                return Ok(None);
            }
            guard_held.grow(ind.as_str().len(), s.limits)?;
            members.insert(Individual::Named(ind.clone()));
        }
        Some(C::ObjectOneOf(members))
    } else {
        None
    };
    let mut held = Held::new(s.meter);
    let mut out = Vec::new();
    let mut used_guard_prop = false;
    for rule in rules {
        if rule.head.is_empty() {
            return Ok(None);
        }
        // Collect body constraints per variable.
        let mut body_held = Held::new(s.meter);
        let mut class_atoms: BTreeMap<&str, Vec<C>> = BTreeMap::new();
        let mut edges: BTreeMap<&str, Vec<(ObjectPropertyExpression, &str)>> = BTreeMap::new();
        let mut data_held = Held::new(s.meter);
        let mut data_ranges: BTreeMap<&str, Vec<&R>> = BTreeMap::new();
        let mut data_props: Vec<(&str, &DataProperty, &SwrlDArg)> = Vec::new();
        for atom in &rule.body {
            if !s.spend(1)? {
                return Ok(None);
            }
            let (var, ce) = match atom {
                SwrlAtom::ClassAtom(ce, SwrlIArg::Variable(v)) => {
                    let Some(ce) = work_result(s.copy_class(ce, &mut body_held))? else {
                        return Ok(None);
                    };
                    (v, ce)
                }
                SwrlAtom::ObjectPropertyAtom(p, SwrlIArg::Variable(a), SwrlIArg::Variable(b)) => {
                    if a == b {
                        body_held.grow(p.named().as_str().len(), s.limits)?;
                        (a, C::ObjectHasSelf(p.clone()))
                    } else {
                        body_held.grow(p.named().as_str().len().saturating_mul(2), s.limits)?;
                        rollup_push(
                            &mut edges,
                            a.as_str(),
                            (p.clone(), b.as_str()),
                            &mut body_held,
                            s,
                        )?;
                        rollup_push(
                            &mut edges,
                            b.as_str(),
                            (p.inverse(), a.as_str()),
                            &mut body_held,
                            s,
                        )?;
                        continue;
                    }
                }
                SwrlAtom::ObjectPropertyAtom(p, SwrlIArg::Variable(a), SwrlIArg::Individual(b)) => {
                    body_held.grow(has_value_heap(p, b), s.limits)?;
                    (a, C::ObjectHasValue(p.clone(), b.clone()))
                }
                SwrlAtom::ObjectPropertyAtom(p, SwrlIArg::Individual(a), SwrlIArg::Variable(b)) => {
                    body_held.grow(has_value_heap(p, a), s.limits)?;
                    (b, C::ObjectHasValue(p.inverse(), a.clone()))
                }
                SwrlAtom::DataPropertyAtom(dp, SwrlIArg::Variable(a), darg) => {
                    data_held.push(&mut data_props, (a.as_str(), dp, darg), s.limits)?;
                    continue;
                }
                SwrlAtom::DataRangeAtom(dr, SwrlDArg::Variable(v)) => {
                    rollup_push(&mut data_ranges, v.as_str(), dr, &mut data_held, s)?;
                    continue;
                }
                SwrlAtom::SameIndividualAtom(SwrlIArg::Variable(v), SwrlIArg::Individual(i))
                | SwrlAtom::SameIndividualAtom(SwrlIArg::Individual(i), SwrlIArg::Variable(v)) => {
                    body_held.grow(nominal_heap(i), s.limits)?;
                    (v, C::ObjectOneOf(BTreeSet::from([i.clone()])))
                }
                // Ground body atoms, DifferentIndividualsAtom, BuiltInAtom, etc. are dropped
                // (dropping a body conjunct strictly strengthens the rule, preserving upper-bound soundness).
                _ => continue,
            };
            rollup_push(&mut class_atoms, var.as_str(), ce, &mut body_held, s)?;
        }
        for (a, dp, darg) in data_props {
            if !s.spend(1)? {
                return Ok(None);
            }
            let ce = match darg {
                SwrlDArg::Literal(lit) => {
                    body_held.grow(data_value_heap(dp, lit), s.limits)?;
                    C::DataHasValue(dp.clone(), lit.clone())
                }
                SwrlDArg::Variable(dv) => {
                    let rs = data_ranges.get(dv.as_str()).map_or(&[][..], Vec::as_slice);
                    let parts = rs.iter().copied().map(Cow::Borrowed);
                    let Some(dr) = work_result(intersect_drs(parts, &mut body_held, s))? else {
                        return Ok(None);
                    };
                    body_held.grow(size_of::<DataProperty>() + dp.as_str().len(), s.limits)?;
                    C::DataSomeValuesFrom(vec![dp.clone()], dr)
                }
            };
            rollup_push(&mut class_atoms, a, ce, &mut body_held, s)?;
        }
        drop((data_ranges, data_held));

        for head_atom in &rule.head {
            if !s.spend(1)? {
                return Ok(None);
            }
            let before = held.bytes;
            let (root_var, rhs) = match head_atom {
                SwrlAtom::ClassAtom(ce, SwrlIArg::Variable(v)) => {
                    let Some(ce) = work_result(s.copy_class(ce, &mut held))? else {
                        return Ok(None);
                    };
                    (v.as_str(), ce)
                }
                SwrlAtom::ObjectPropertyAtom(p, SwrlIArg::Variable(v), SwrlIArg::Individual(b)) => {
                    held.grow(has_value_heap(p, b), s.limits)?;
                    (v.as_str(), C::ObjectHasValue(p.clone(), b.clone()))
                }
                SwrlAtom::ObjectPropertyAtom(p, SwrlIArg::Individual(a), SwrlIArg::Variable(v)) => {
                    held.grow(has_value_heap(p, a), s.limits)?;
                    (v.as_str(), C::ObjectHasValue(p.inverse(), a.clone()))
                }
                SwrlAtom::DataPropertyAtom(dp, SwrlIArg::Variable(v), SwrlDArg::Literal(l)) => {
                    held.grow(data_value_heap(dp, l), s.limits)?;
                    (v.as_str(), C::DataHasValue(dp.clone(), l.clone()))
                }
                SwrlAtom::SameIndividualAtom(SwrlIArg::Variable(v), SwrlIArg::Individual(b))
                | SwrlAtom::SameIndividualAtom(SwrlIArg::Individual(b), SwrlIArg::Variable(v)) => {
                    held.grow(nominal_heap(b), s.limits)?;
                    let mut set = BTreeSet::new();
                    set.insert(b.clone());
                    (v.as_str(), C::ObjectOneOf(set))
                }
                SwrlAtom::DifferentIndividualsAtom(
                    SwrlIArg::Variable(v),
                    SwrlIArg::Individual(b),
                )
                | SwrlAtom::DifferentIndividualsAtom(
                    SwrlIArg::Individual(b),
                    SwrlIArg::Variable(v),
                ) => {
                    held.grow(nominal_heap(b).saturating_add(size_of::<C>()), s.limits)?;
                    let mut set = BTreeSet::new();
                    set.insert(b.clone());
                    (
                        v.as_str(),
                        C::ObjectComplementOf(Box::new(C::ObjectOneOf(set))),
                    )
                }
                SwrlAtom::ObjectPropertyAtom(
                    head_p,
                    SwrlIArg::Variable(x),
                    SwrlIArg::Variable(z),
                ) if x != z => {
                    let Some((raw_chain, path_held)) =
                        find_body_path(&edges, x.as_str(), z.as_str(), s)?
                    else {
                        return Ok(None);
                    };
                    let Some((chain, sup)) =
                        normalize_chain_for_head(raw_chain, head_p, &mut held, s)?
                    else {
                        return Ok(None);
                    };
                    let active_guard = if guard.is_some() { guard_prop } else { None };
                    let Some(ax) = emit_chain_axiom(chain, sup, active_guard, &mut held, s)? else {
                        return Ok(None);
                    };
                    drop(path_held);
                    if active_guard.is_some() {
                        used_guard_prop = true;
                    }
                    let kept = before.saturating_add(dl_reduce::axiom_retained_heap_bytes(&ax));
                    if kept > held.bytes {
                        held.grow(kept - held.bytes, s.limits)?;
                    } else {
                        held.trim_to(kept);
                    }
                    held.push(&mut out, ax, s.limits)?;
                    continue;
                }
                // Ground head or non-path 2-variable head cannot be rolled up into a single SubClassOf or property chain.
                _ => return Ok(None),
            };

            let mut visited_held = Held::new(s.meter);
            let mut visited = BTreeSet::new();
            let Some(mut lhs) = rollup_tree(
                0,
                root_var,
                &class_atoms,
                &edges,
                &mut visited,
                &mut visited_held,
                &mut held,
                s,
            )?
            else {
                return Ok(None);
            };
            drop((visited, visited_held));
            if let Some(g) = &guard_ce {
                let Some(guard) = work_result(s.copy_class(g, &mut held))? else {
                    return Ok(None);
                };
                let mut parts_held = Held::new(s.meter);
                parts_held.grow(2 * size_of::<C>(), s.limits)?;
                let Some(guarded) = work_result(intersect_ces(vec![guard, lhs], &mut held, s))?
                else {
                    return Ok(None);
                };
                lhs = guarded;
            }
            let ax = K::SubClassOf(lhs, rhs);
            let Some(heap) =
                work_result(dl_reduce::axiom_retained_heap_bytes_poll(&ax, &mut |n| {
                    s.tick(n)
                }))?
            else {
                return Ok(None);
            };
            held.trim_to(before.saturating_add(heap));
            held.push(&mut out, ax, s.limits)?;
        }
    }
    if used_guard_prop
        && let (Some(inds), Some(gp)) = (guard, guard_prop)
        && !emit_guard_loops(inds, gp, &mut out, &mut held, s)?
    {
        return Ok(None);
    }
    Ok(Some((out, held)))
}

fn rollup_push<K: Ord, V>(
    map: &mut BTreeMap<K, Vec<V>>,
    key: K,
    value: V,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<(), Error> {
    let len = map.len();
    if !map.contains_key(&key) {
        let bytes = dl_reduce::btree_map_bytes::<K, Vec<V>>(len + 1)
            - dl_reduce::btree_map_bytes::<K, Vec<V>>(len);
        held.grow(bytes, s.limits)?;
    }
    held.push(map.entry(key).or_default(), value, s.limits)
}

fn nominal_heap(ind: &Individual) -> usize {
    dl_reduce::btree_set_bytes::<Individual>(1).saturating_add(dl_reduce::ind_retained_bytes(ind))
}

fn has_value_heap(prop: &ObjectPropertyExpression, ind: &Individual) -> usize {
    prop.named()
        .as_str()
        .len()
        .saturating_add(dl_reduce::ind_retained_bytes(ind))
}

fn data_value_heap(prop: &DataProperty, lit: &Literal) -> usize {
    prop.as_str()
        .len()
        .saturating_add(dl_reduce::lit_retained_bytes(lit))
}

// Both later OWL passes and drop recurse through the constructed fillers.
// Keep this optional strengthening shallow and let exact grounding handle long paths.
#[allow(clippy::too_many_arguments)]
fn rollup_tree<'a>(
    depth: usize,
    node: &'a str,
    class_atoms: &BTreeMap<&'a str, Vec<C>>,
    edges: &BTreeMap<&'a str, Vec<(ObjectPropertyExpression, &'a str)>>,
    visited: &mut BTreeSet<&'a str>,
    visited_held: &mut Held<'_>,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<Option<C>, Error> {
    visited_held.insert_tree(visited, node, s.limits)?;
    let mut parts_held = Held::new(s.meter);
    let mut parts = Vec::new();
    for ce in class_atoms.get(node).into_iter().flatten() {
        if !s.spend(1)? {
            return Ok(None);
        }
        let Some(ce) = work_result(s.copy_class(ce, held))? else {
            return Ok(None);
        };
        parts_held.push(&mut parts, ce, s.limits)?;
    }
    for (prop, next) in edges.get(node).into_iter().flatten() {
        if !s.spend(1)? {
            return Ok(None);
        }
        if !visited.contains(next) {
            const MAX_ROLLUP_EDGES: usize = 16;
            if depth >= MAX_ROLLUP_EDGES {
                return Ok(None);
            }
            let Some(child) = rollup_tree(
                depth + 1,
                next,
                class_atoms,
                edges,
                visited,
                visited_held,
                held,
                s,
            )?
            else {
                return Ok(None);
            };
            held.grow(
                prop.named().as_str().len().saturating_add(size_of::<C>()),
                s.limits,
            )?;
            parts_held.push(
                &mut parts,
                C::ObjectSomeValuesFrom(prop.clone(), Box::new(child)),
                s.limits,
            )?;
        }
    }
    work_result(intersect_ces(parts, held, s))
}

// ------------------------------------------------------------------ Stage 3: entailed ABox facts ------

fn literal_payload(l: &Literal) -> usize {
    l.value()
        .len()
        .saturating_add(l.datatype().len())
        .saturating_add(l.language().map_or(0, str::len))
}

fn literal_bytes(l: &Literal) -> usize {
    size_of::<Literal>().saturating_add(literal_payload(l))
}

/// Soundly entailed ABox facts over the ontology's named individuals `0..n`.
struct Facts<'a, 'm> {
    inds: &'a [NamedIndividual],
    ind_idx: FxHashMap<&'a str, usize>,
    /// Entailed named class IRIs for each named individual index (sorted).
    types: Vec<Vec<String>>,
    /// Entailed named class IRIs as a fast set per individual.
    type_sets: Vec<FxHashSet<String>>,
    /// Inverted index for class disjointness groups: each participating named class IRI
    /// maps to sorted `(group_id, repeated)` postings, where `repeated == true` means that
    /// class appeared at least twice in the same `DisjointClasses` / `DisjointUnion` (or
    /// binary complement/bottom-intersection) group.
    disjoint_class_groups: FxHashMap<String, Vec<(u32, bool)>>,
    /// Union-find parent array for entailed `SameIndividual` classes.
    same_parent: Vec<usize>,
    /// Inverted index for `DifferentIndividuals` groups on canonical representatives
    /// (built after final equality unions): `diff_ind_groups[rep]` holds sorted group IDs.
    diff_ind_groups: Vec<Vec<u32>>,
    /// Entailed object property edges: `prop_iri -> sorted Vec<(subj_idx, obj_idx)>`.
    obj_edges: BTreeMap<String, Vec<(usize, usize)>>,
    obj_edge_sets: FxHashMap<String, FxHashSet<(usize, usize)>>,
    /// Entailed data property edges: `dp_iri -> Vec<(subj_idx, Literal)>`.
    data_edges: BTreeMap<String, Vec<(usize, Literal)>>,
    /// Functional data properties declared in the ontology.
    functional_dp: FxHashSet<String>,
    /// Object property domains & ranges (named classes only, for sound candidate pruning).
    op_domains: FxHashMap<String, Vec<String>>,
    op_ranges: FxHashMap<String, Vec<String>>,
    dp_domains: FxHashMap<String, Vec<String>>,
    /// Class equivalences to `ObjectOneOf` sets (for sound candidate pruning).
    one_of_equiv: FxHashMap<String, Vec<usize>>,
    /// Metered OWL 2 `dtcheck` cache for exact `DataRange` membership evaluation.
    data_ranges: RefCell<DataRangeCache<'m>>,
    /// Retained memory grant released automatically when `Facts` is dropped.
    _held: Held<'m>,
}

impl<'a, 'm> Facts<'a, 'm> {
    fn find(&self, mut x: usize) -> usize {
        while self.same_parent[x] != x {
            x = self.same_parent[x];
        }
        x
    }

    fn union(parent: &mut [usize], a: usize, b: usize) -> bool {
        let mut ra = a;
        while parent[ra] != ra {
            ra = parent[ra];
        }
        let mut rb = b;
        while parent[rb] != rb {
            rb = parent[rb];
        }
        if ra == rb {
            return false;
        }
        if ra < rb {
            parent[rb] = ra;
        } else {
            parent[ra] = rb;
        }
        true
    }

    fn same(&self, a: usize, b: usize) -> bool {
        self.find(a) == self.find(b)
    }

    /// Checks whether two sorted class-disjointness posting lists clash under `same_class`,
    /// metering every step via `Scratch::spend`.
    fn class_postings_clash(
        same_class: bool,
        pa: &[(u32, bool)],
        pb: &[(u32, bool)],
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        if same_class {
            for &(_, rep) in pa {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if rep {
                    return Ok(Some(true));
                }
            }
            return Ok(Some(false));
        }
        if pa.len().saturating_mul(4) < pb.len() {
            for &(gid, _) in pa {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if pb.binary_search_by_key(&gid, |&(g, _)| g).is_ok() {
                    return Ok(Some(true));
                }
            }
        } else if pb.len().saturating_mul(4) < pa.len() {
            for &(gid, _) in pb {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if pa.binary_search_by_key(&gid, |&(g, _)| g).is_ok() {
                    return Ok(Some(true));
                }
            }
        } else {
            let (mut i, mut j) = (0usize, 0usize);
            while i < pa.len() && j < pb.len() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                match pa[i].0.cmp(&pb[j].0) {
                    std::cmp::Ordering::Less => i += 1,
                    std::cmp::Ordering::Greater => j += 1,
                    std::cmp::Ordering::Equal => return Ok(Some(true)),
                }
            }
        }
        Ok(Some(false))
    }

    /// Checks whether two sorted individual-disjointness group lists share any group ID,
    /// metering every step via `Scratch::spend`.
    fn ind_postings_intersect(
        ga: &[u32],
        gb: &[u32],
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        if ga.is_empty() || gb.is_empty() {
            return Ok(Some(false));
        }
        if ga.len().saturating_mul(4) < gb.len() {
            for &gid in ga {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if gb.binary_search(&gid).is_ok() {
                    return Ok(Some(true));
                }
            }
        } else if gb.len().saturating_mul(4) < ga.len() {
            for &gid in gb {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if ga.binary_search(&gid).is_ok() {
                    return Ok(Some(true));
                }
            }
        } else {
            let (mut i, mut j) = (0usize, 0usize);
            while i < ga.len() && j < gb.len() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                match ga[i].cmp(&gb[j]) {
                    std::cmp::Ordering::Less => i += 1,
                    std::cmp::Ordering::Greater => j += 1,
                    std::cmp::Ordering::Equal => return Ok(Some(true)),
                }
            }
        }
        Ok(Some(false))
    }

    fn diff(&self, a: usize, b: usize, s: &Scratch<'_>) -> Result<Option<bool>, Error> {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return Ok(Some(false));
        }
        if !self.diff_ind_groups.is_empty() {
            match Self::ind_postings_intersect(
                &self.diff_ind_groups[ra],
                &self.diff_ind_groups[rb],
                s,
            )? {
                Some(true) => return Ok(Some(true)),
                Some(false) => {}
                None => return Ok(None),
            }
        }
        // Any disjoint pair of entailed named classes proves `a != b` in every model.
        if !self.disjoint_class_groups.is_empty() {
            for ca in &self.types[a] {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if let Some(pa) = self.disjoint_class_groups.get(ca.as_str()) {
                    for cb in &self.types[b] {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        if let Some(pb) = self.disjoint_class_groups.get(cb.as_str()) {
                            match Self::class_postings_clash(ca == cb, pa, pb, s)? {
                                Some(true) => return Ok(Some(true)),
                                Some(false) => {}
                                None => return Ok(None),
                            }
                        }
                    }
                }
            }
        }
        Ok(Some(false))
    }

    fn ind_disjoint_from_class(
        &self,
        a: usize,
        cls_iri: &str,
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        if cls_iri == crate::vocab::OWL_NOTHING {
            return Ok(Some(true));
        }
        if let Some(pc) = self.disjoint_class_groups.get(cls_iri) {
            for ca in &self.types[a] {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if let Some(pa) = self.disjoint_class_groups.get(ca.as_str()) {
                    match Self::class_postings_clash(ca.as_str() == cls_iri, pa, pc, s)? {
                        Some(true) => return Ok(Some(true)),
                        Some(false) => {}
                        None => return Ok(None),
                    }
                }
            }
        }
        Ok(Some(false))
    }

    fn eval_data_range(
        &self,
        dr: &DataRange,
        lit: &Literal,
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        builtins::eval_data_range(dr, lit, &self.data_ranges, s)
    }

    /// Returns `Ok(None)` when the work budget is exhausted.
    fn has_class_expr(&self, a: usize, ce: &C, s: &Scratch<'_>) -> Result<Option<bool>, Error> {
        if !s.spend(1)? {
            return Ok(None);
        }
        match ce {
            C::Class(c) => Ok(Some(
                c.as_str() == crate::vocab::OWL_THING || self.type_sets[a].contains(c.as_str()),
            )),
            C::ObjectIntersectionOf(cs) => {
                for c in cs {
                    let Some(h) = self.has_class_expr(a, c, s)? else {
                        return Ok(None);
                    };
                    if !h {
                        return Ok(Some(false));
                    }
                }
                Ok(Some(true))
            }
            C::ObjectUnionOf(cs) => {
                for c in cs {
                    let Some(h) = self.has_class_expr(a, c, s)? else {
                        return Ok(None);
                    };
                    if h {
                        return Ok(Some(true));
                    }
                }
                Ok(Some(false))
            }
            C::ObjectOneOf(is) => {
                for i in is {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if let Individual::Named(n) = i
                        && self
                            .ind_idx
                            .get(n.as_str())
                            .is_some_and(|&b| self.same(a, b))
                    {
                        return Ok(Some(true));
                    }
                }
                Ok(Some(false))
            }
            C::ObjectHasValue(p, Individual::Named(n)) => Ok(Some(
                self.ind_idx
                    .get(n.as_str())
                    .is_some_and(|&b| self.has_obj_edge(p, a, b)),
            )),
            C::DataHasValue(dp, lit) => self.has_data_edge(dp.as_str(), a, lit, s),
            C::ObjectSomeValuesFrom(p, f) => match p {
                ObjectPropertyExpression::Property(op) => {
                    if op.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY {
                        for b in 0..self.inds.len() {
                            if !s.spend(1)? {
                                return Ok(None);
                            }
                            let Some(h) = self.has_class_expr(b, f, s)? else {
                                return Ok(None);
                            };
                            if h {
                                return Ok(Some(true));
                            }
                        }
                        return Ok(Some(false));
                    }
                    if let Some(edges) = self.obj_edges.get(op.as_str()) {
                        let start = edges.partition_point(|&(u, _)| u < a);
                        for &(u, v) in &edges[start..] {
                            if u != a {
                                break;
                            }
                            if !s.spend(1)? {
                                return Ok(None);
                            }
                            let Some(h) = self.has_class_expr(v, f, s)? else {
                                return Ok(None);
                            };
                            if h {
                                return Ok(Some(true));
                            }
                        }
                    }
                    Ok(Some(false))
                }
                ObjectPropertyExpression::InverseOf(op) => {
                    if op.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY {
                        for b in 0..self.inds.len() {
                            if !s.spend(1)? {
                                return Ok(None);
                            }
                            let Some(h) = self.has_class_expr(b, f, s)? else {
                                return Ok(None);
                            };
                            if h {
                                return Ok(Some(true));
                            }
                        }
                        return Ok(Some(false));
                    }
                    if let Some(edges) = self.obj_edges.get(op.as_str()) {
                        for &(u, v) in edges {
                            if !s.spend(1)? {
                                return Ok(None);
                            }
                            if v == a {
                                let Some(h) = self.has_class_expr(u, f, s)? else {
                                    return Ok(None);
                                };
                                if h {
                                    return Ok(Some(true));
                                }
                            }
                        }
                    }
                    Ok(Some(false))
                }
            },
            C::ObjectComplementOf(inner) => match inner.as_ref() {
                C::Class(c) => self.ind_disjoint_from_class(a, c.as_str(), s),
                C::ObjectOneOf(is) => {
                    for i in is {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        let ok = match i {
                            Individual::Named(n) => match self.ind_idx.get(n.as_str()) {
                                Some(&b) => match self.diff(a, b, s)? {
                                    Some(d) => d,
                                    None => return Ok(None),
                                },
                                None => false,
                            },
                            _ => false,
                        };
                        if !ok {
                            return Ok(Some(false));
                        }
                    }
                    Ok(Some(true))
                }
                _ => Ok(Some(false)),
            },
            _ => Ok(Some(false)),
        }
    }

    fn has_obj_edge(&self, p: &ObjectPropertyExpression, a: usize, b: usize) -> bool {
        match p {
            ObjectPropertyExpression::Property(op) => {
                if op.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY {
                    return true;
                }
                if op.as_str() == crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY {
                    return false;
                }
                self.obj_edge_sets
                    .get(op.as_str())
                    .is_some_and(|s| s.contains(&(a, b)))
            }
            ObjectPropertyExpression::InverseOf(op) => {
                if op.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY {
                    return true;
                }
                if op.as_str() == crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY {
                    return false;
                }
                self.obj_edge_sets
                    .get(op.as_str())
                    .is_some_and(|s| s.contains(&(b, a)))
            }
        }
    }

    fn has_data_edge(
        &self,
        dp: &str,
        a: usize,
        lit: &Literal,
        s: &Scratch<'_>,
    ) -> Result<Option<bool>, Error> {
        if let Some(edges) = self.data_edges.get(dp) {
            for (u, l) in edges {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if *u == a && builtins::metered_eq(l, lit, s)? == Some(true) {
                    return Ok(Some(true));
                }
            }
        }
        Ok(Some(false))
    }

    fn build(
        inds: &'a [NamedIndividual],
        sat: &Saturation,
        axioms: &[&K],
        s: &Scratch<'m>,
    ) -> Result<Option<Self>, Error> {
        let n = inds.len();
        let mut kept_held = Held::new(s.meter);
        let mut build_held = Held::new(s.meter);

        kept_held.grow(
            n.saturating_mul(
                size_of::<(&str, usize)>()
                    + 16
                    + size_of::<Vec<String>>()
                    + size_of::<FxHashSet<String>>()
                    + size_of::<usize>(),
            ),
            s.limits,
        )?;

        let mut ind_idx: FxHashMap<&'a str, usize> = FxHashMap::default();
        for (i, ind) in inds.iter().enumerate() {
            if !s.spend(1)? {
                return Ok(None);
            }
            ind_idx.insert(ind.as_str(), i);
        }
        let mut types: Vec<Vec<String>> = vec![Vec::new(); n];
        let mut type_sets: Vec<FxHashSet<String>> = vec![FxHashSet::default(); n];
        let mut failed: Option<Error> = None;
        let mut over = false;
        let _ = sat.visit_realization(&mut |ind, classes| {
            let Some(&i) = ind_idx.get(ind) else {
                return true;
            };
            for c in classes {
                match s.spend(1) {
                    Ok(true) => {}
                    Ok(false) => {
                        over = true;
                        return false;
                    }
                    Err(e) => {
                        failed = Some(e);
                        return false;
                    }
                }
                if !type_sets[i].contains(c)
                    && let Err(e) = kept_held
                        .insert_set_with(&mut type_sets[i], c.len(), s.limits, || c.to_owned())
                        .and_then(|()| {
                            kept_held.push_with(&mut types[i], c.len(), s.limits, || c.to_owned())
                        })
                {
                    failed = Some(e);
                    return false;
                }
            }
            true
        });
        if let Some(e) = failed {
            return Err(e);
        }
        if over {
            return Ok(None);
        }
        for ts in &mut types {
            ts.sort_unstable();
        }

        let mut disjoint_class_groups: FxHashMap<String, Vec<(u32, bool)>> = FxHashMap::default();
        let mut next_class_gid: u32 = 0;
        let mut same_parent: Vec<usize> = (0..n).collect();
        let mut raw_diff_groups: Vec<Vec<usize>> = Vec::new();
        let mut raw_obj: Vec<(ObjectPropertyExpression, usize, usize)> = Vec::new();
        let mut raw_data: Vec<(String, usize, Literal)> = Vec::new();
        let mut sub_op: Vec<(ObjectPropertyExpression, ObjectPropertyExpression)> = Vec::new();
        let mut chains: Vec<(Vec<ObjectPropertyExpression>, ObjectPropertyExpression)> = Vec::new();
        let mut transitive_op: Vec<ObjectPropertyExpression> = Vec::new();
        let mut reflexive_op: Vec<ObjectPropertyExpression> = Vec::new();
        let mut functional_op: Vec<ObjectPropertyExpression> = Vec::new();
        let mut inv_functional_op: Vec<ObjectPropertyExpression> = Vec::new();
        let mut sub_dp: Vec<(String, String)> = Vec::new();
        let mut functional_dp: FxHashSet<String> = FxHashSet::default();
        let mut op_domains: FxHashMap<String, Vec<String>> = FxHashMap::default();
        let mut op_ranges: FxHashMap<String, Vec<String>> = FxHashMap::default();
        let mut dp_domains: FxHashMap<String, Vec<String>> = FxHashMap::default();
        let mut one_of_equiv: FxHashMap<String, Vec<usize>> = FxHashMap::default();
        let mut class_has_val: Vec<(String, ObjectPropertyExpression, usize)> = Vec::new();
        let mut class_data_val: Vec<(String, String, Literal)> = Vec::new();
        let mut class_has_self: Vec<(String, ObjectPropertyExpression)> = Vec::new();
        let mut def_map: FxHashMap<Datatype, Arc<DataRange>> = FxHashMap::default();

        let add_class_disjoint_group = |groups: &mut FxHashMap<String, Vec<(u32, bool)>>,
                                        next_gid: &mut u32,
                                        kept: &mut Held<'m>,
                                        members: &mut [&str]|
         -> Result<Option<()>, Error> {
            if members.len() < 2 {
                return Ok(Some(()));
            }
            sort(members, s.limits)?;
            let gid = *next_gid;
            *next_gid = next_gid.checked_add(1).ok_or(Error::Memory {
                used: usize::MAX,
                limit: s.limits.max_memory.unwrap_or(usize::MAX),
            })?;
            let mut i = 0usize;
            while i < members.len() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let cls = members[i];
                let mut j = i + 1;
                while j < members.len() && members[j] == cls {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    j += 1;
                }
                let repeated = j - i >= 2;
                if !groups.contains_key(cls) {
                    kept.insert_map_with(groups, cls.len(), s.limits, || {
                        (cls.to_owned(), Vec::new())
                    })?;
                }
                let list = groups.get_mut(cls).expect("inserted above");
                kept.push(list, (gid, repeated), s.limits)?;
                i = j;
            }
            Ok(Some(()))
        };

        for &ax in axioms {
            if !s.spend(1)? {
                return Ok(None);
            }
            match ax {
                K::DatatypeDefinition(dt, dr) => {
                    if !crate::vocab::is_reserved(dt.as_str()) {
                        let bytes = dt
                            .as_str()
                            .len()
                            .saturating_add(dtcheck::range::data_range_bytes(dr))
                            .saturating_add(size_of::<(Datatype, Arc<DataRange>)>() + 24);
                        build_held.grow(bytes, s.limits)?;
                        def_map.insert(dt.clone(), Arc::new(dr.clone()));
                    }
                }
                K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
                    let mut tmp_held = Held::new(s.meter);
                    let mut named: Vec<&str> = Vec::new();
                    for c in cs {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        if let C::Class(cls) = c {
                            tmp_held.push(&mut named, cls.as_str(), s.limits)?;
                        }
                    }
                    if add_class_disjoint_group(
                        &mut disjoint_class_groups,
                        &mut next_class_gid,
                        &mut kept_held,
                        &mut named,
                    )?
                    .is_none()
                    {
                        return Ok(None);
                    }
                }
                K::SubClassOf(C::Class(a), C::ObjectComplementOf(b)) => {
                    if let C::Class(b) = b.as_ref() {
                        let mut pair = [a.as_str(), b.as_str()];
                        if add_class_disjoint_group(
                            &mut disjoint_class_groups,
                            &mut next_class_gid,
                            &mut kept_held,
                            &mut pair,
                        )?
                        .is_none()
                        {
                            return Ok(None);
                        }
                    }
                }
                K::SubClassOf(C::ObjectIntersectionOf(cs), C::Class(bot))
                    if bot.as_str() == crate::vocab::OWL_NOTHING && cs.len() == 2 =>
                {
                    let mut it = cs.iter();
                    if let (Some(C::Class(a)), Some(C::Class(b))) = (it.next(), it.next()) {
                        let mut pair = [a.as_str(), b.as_str()];
                        if add_class_disjoint_group(
                            &mut disjoint_class_groups,
                            &mut next_class_gid,
                            &mut kept_held,
                            &mut pair,
                        )?
                        .is_none()
                        {
                            return Ok(None);
                        }
                    }
                }
                K::SubClassOf(C::Class(c), rhs) => {
                    collect_rhs_value_implications(
                        c.as_str(),
                        rhs,
                        &ind_idx,
                        &mut class_has_val,
                        &mut class_data_val,
                        &mut class_has_self,
                        &mut build_held,
                        s.limits,
                    )?;
                }
                K::EquivalentClasses(cs) => {
                    let mut named_cls: Vec<&str> = Vec::new();
                    let mut one_of_inds: Option<Vec<usize>> = None;
                    for c in cs {
                        match c {
                            C::Class(k) => named_cls.push(k.as_str()),
                            C::ObjectOneOf(is) => {
                                let mut ids = Vec::new();
                                if is.iter().all(|i| match i {
                                    Individual::Named(ni) => {
                                        if let Some(&idx) = ind_idx.get(ni.as_str()) {
                                            ids.push(idx);
                                            true
                                        } else {
                                            false
                                        }
                                    }
                                    _ => false,
                                }) {
                                    one_of_inds = Some(ids);
                                }
                            }
                            C::ObjectIntersectionOf(parts) => {
                                for p in parts {
                                    if let C::ObjectOneOf(is) = p {
                                        let mut ids = Vec::new();
                                        if is.iter().all(|i| match i {
                                            Individual::Named(ni) => {
                                                if let Some(&idx) = ind_idx.get(ni.as_str()) {
                                                    ids.push(idx);
                                                    true
                                                } else {
                                                    false
                                                }
                                            }
                                            _ => false,
                                        }) {
                                            one_of_inds = Some(ids);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(ids) = one_of_inds {
                        for cls in &named_cls {
                            kept_held.grow(
                                cls.len()
                                    + ids.len().saturating_mul(size_of::<usize>())
                                    + size_of::<(String, Vec<usize>)>()
                                    + 16,
                                s.limits,
                            )?;
                            one_of_equiv.insert((*cls).to_owned(), ids.clone());
                        }
                    }
                    for cls in &named_cls {
                        for other in cs {
                            collect_rhs_value_implications(
                                cls,
                                other,
                                &ind_idx,
                                &mut class_has_val,
                                &mut class_data_val,
                                &mut class_has_self,
                                &mut build_held,
                                s.limits,
                            )?;
                        }
                    }
                }
                K::SameIndividual(is) => {
                    let mut first: Option<usize> = None;
                    for i in is {
                        if let Individual::Named(ni) = i
                            && let Some(&idx) = ind_idx.get(ni.as_str())
                        {
                            match first {
                                None => first = Some(idx),
                                Some(f) => {
                                    Self::union(&mut same_parent, f, idx);
                                }
                            }
                        }
                    }
                }
                K::DifferentIndividuals(is) => {
                    let mut ids: Vec<usize> = Vec::new();
                    for i in is {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        if let Individual::Named(ni) = i
                            && let Some(&idx) = ind_idx.get(ni.as_str())
                        {
                            build_held.push(&mut ids, idx, s.limits)?;
                        }
                    }
                    if ids.len() >= 2 {
                        build_held.push(&mut raw_diff_groups, ids, s.limits)?;
                    }
                }
                K::ObjectPropertyAssertion(p, Individual::Named(a), Individual::Named(b)) => {
                    if let (Some(&ia), Some(&ib)) =
                        (ind_idx.get(a.as_str()), ind_idx.get(b.as_str()))
                    {
                        build_held.grow(p.named().as_str().len(), s.limits)?;
                        build_held.push(&mut raw_obj, (p.clone(), ia, ib), s.limits)?;
                    }
                }
                K::ClassAssertion(ce, Individual::Named(a)) => {
                    if let Some(&ia) = ind_idx.get(a.as_str()) {
                        let mut dummy_val = Vec::new();
                        let mut dummy_data = Vec::new();
                        let mut dummy_self = Vec::new();
                        collect_rhs_value_implications(
                            "",
                            ce,
                            &ind_idx,
                            &mut dummy_val,
                            &mut dummy_data,
                            &mut dummy_self,
                            &mut build_held,
                            s.limits,
                        )?;
                        for (_, p, ib) in dummy_val {
                            build_held.push(&mut raw_obj, (p, ia, ib), s.limits)?;
                        }
                        for (_, dp, lit) in dummy_data {
                            build_held.push(&mut raw_data, (dp, ia, lit), s.limits)?;
                        }
                        for (_, p) in dummy_self {
                            build_held.push(&mut raw_obj, (p, ia, ia), s.limits)?;
                        }
                    }
                }
                K::DataPropertyAssertion(dp, Individual::Named(a), lit) => {
                    if let Some(&ia) = ind_idx.get(a.as_str()) {
                        build_held.grow(dp.as_str().len() + literal_bytes(lit), s.limits)?;
                        build_held.push(
                            &mut raw_data,
                            (dp.as_str().to_owned(), ia, lit.clone()),
                            s.limits,
                        )?;
                    }
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(a), b) => {
                    build_held.grow(
                        a.named().as_str().len() + b.named().as_str().len(),
                        s.limits,
                    )?;
                    build_held.push(&mut sub_op, (a.clone(), b.clone()), s.limits)?;
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), b) => {
                    let chain_bytes: usize = ps
                        .iter()
                        .map(|p| size_of::<ObjectPropertyExpression>() + p.named().as_str().len())
                        .sum();
                    build_held.grow(chain_bytes + b.named().as_str().len(), s.limits)?;
                    build_held.push(&mut chains, (ps.clone(), b.clone()), s.limits)?;
                }
                K::EquivalentObjectProperties(ps) => {
                    let ps: Vec<_> = ps.iter().cloned().collect();
                    for i in 0..ps.len() {
                        let next = (i + 1) % ps.len();
                        if i != next {
                            build_held.grow(
                                ps[i].named().as_str().len() + ps[next].named().as_str().len(),
                                s.limits,
                            )?;
                            build_held.push(
                                &mut sub_op,
                                (ps[i].clone(), ps[next].clone()),
                                s.limits,
                            )?;
                        }
                    }
                }
                K::InverseObjectProperties(a, b) => {
                    let b_len = a.named().as_str().len() + b.named().as_str().len();
                    build_held.grow(b_len * 2, s.limits)?;
                    build_held.push(&mut sub_op, (a.clone(), b.inverse()), s.limits)?;
                    build_held.push(&mut sub_op, (b.clone(), a.inverse()), s.limits)?;
                }
                K::SymmetricObjectProperty(p) => {
                    build_held.grow(p.named().as_str().len() * 2, s.limits)?;
                    build_held.push(&mut sub_op, (p.clone(), p.inverse()), s.limits)?;
                }
                K::TransitiveObjectProperty(p) => {
                    build_held.grow(p.named().as_str().len(), s.limits)?;
                    build_held.push(&mut transitive_op, p.clone(), s.limits)?;
                }
                K::ReflexiveObjectProperty(p) => {
                    build_held.grow(p.named().as_str().len(), s.limits)?;
                    build_held.push(&mut reflexive_op, p.clone(), s.limits)?;
                }
                K::FunctionalObjectProperty(p) => {
                    build_held.grow(p.named().as_str().len(), s.limits)?;
                    build_held.push(&mut functional_op, p.clone(), s.limits)?;
                }
                K::InverseFunctionalObjectProperty(p) => {
                    build_held.grow(p.named().as_str().len(), s.limits)?;
                    build_held.push(&mut inv_functional_op, p.clone(), s.limits)?;
                }
                K::ObjectPropertyDomain(ObjectPropertyExpression::Property(p), C::Class(c)) => {
                    if !op_domains.contains_key(p.as_str()) {
                        kept_held.grow(
                            p.as_str().len() + size_of::<(String, Vec<String>)>() + 16,
                            s.limits,
                        )?;
                    }
                    kept_held.grow(c.as_str().len() + size_of::<String>(), s.limits)?;
                    op_domains
                        .entry(p.as_str().to_owned())
                        .or_default()
                        .push(c.as_str().to_owned());
                }
                K::ObjectPropertyRange(ObjectPropertyExpression::Property(p), C::Class(c)) => {
                    if !op_ranges.contains_key(p.as_str()) {
                        kept_held.grow(
                            p.as_str().len() + size_of::<(String, Vec<String>)>() + 16,
                            s.limits,
                        )?;
                    }
                    kept_held.grow(c.as_str().len() + size_of::<String>(), s.limits)?;
                    op_ranges
                        .entry(p.as_str().to_owned())
                        .or_default()
                        .push(c.as_str().to_owned());
                }
                K::SubDataPropertyOf(a, b) => {
                    build_held.grow(a.as_str().len() + b.as_str().len(), s.limits)?;
                    build_held.push(
                        &mut sub_dp,
                        (a.as_str().to_owned(), b.as_str().to_owned()),
                        s.limits,
                    )?;
                }
                K::EquivalentDataProperties(ps) => {
                    let ps: Vec<_> = ps.iter().map(|p| p.as_str().to_owned()).collect();
                    for i in 0..ps.len() {
                        let next = (i + 1) % ps.len();
                        if i != next {
                            build_held.grow(ps[i].len() + ps[next].len(), s.limits)?;
                            build_held.push(
                                &mut sub_dp,
                                (ps[i].clone(), ps[next].clone()),
                                s.limits,
                            )?;
                        }
                    }
                }
                K::FunctionalDataProperty(dp) => {
                    if !functional_dp.contains(dp.as_str()) {
                        kept_held.grow(dp.as_str().len() + size_of::<String>() + 16, s.limits)?;
                        functional_dp.insert(dp.as_str().to_owned());
                    }
                }
                K::DataPropertyDomain(dp, C::Class(c)) => {
                    if !dp_domains.contains_key(dp.as_str()) {
                        kept_held.grow(
                            dp.as_str().len() + size_of::<(String, Vec<String>)>() + 16,
                            s.limits,
                        )?;
                    }
                    kept_held.grow(c.as_str().len() + size_of::<String>(), s.limits)?;
                    dp_domains
                        .entry(dp.as_str().to_owned())
                        .or_default()
                        .push(c.as_str().to_owned());
                }
                _ => {}
            }
        }

        // Propagate class-implied ObjectHasValue / DataHasValue / ObjectHasSelf to entailed instances.
        for (cls, p, b) in class_has_val {
            for (i, set) in type_sets.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if set.contains(&cls) {
                    build_held.grow(p.named().as_str().len(), s.limits)?;
                    build_held.push(&mut raw_obj, (p.clone(), i, b), s.limits)?;
                }
            }
        }
        for (cls, dp, lit) in class_data_val {
            for (i, set) in type_sets.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if set.contains(&cls) {
                    build_held.grow(dp.len() + literal_bytes(&lit), s.limits)?;
                    build_held.push(&mut raw_data, (dp.clone(), i, lit.clone()), s.limits)?;
                }
            }
        }
        for (cls, p) in class_has_self {
            for (i, set) in type_sets.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if set.contains(&cls) {
                    build_held.grow(p.named().as_str().len(), s.limits)?;
                    build_held.push(&mut raw_obj, (p.clone(), i, i), s.limits)?;
                }
            }
        }
        for p in &reflexive_op {
            for i in 0..n {
                if !s.spend(1)? {
                    return Ok(None);
                }
                build_held.grow(p.named().as_str().len(), s.limits)?;
                build_held.push(&mut raw_obj, (p.clone(), i, i), s.limits)?;
            }
        }

        // Close object property edges under hierarchy, inverses, transitivity, chains, SameIndividual & functionality.
        let mut obj_edge_sets: FxHashMap<String, FxHashSet<(usize, usize)>> = FxHashMap::default();
        let insert_ope = |sets: &mut FxHashMap<String, FxHashSet<(usize, usize)>>,
                          kept: &mut Held<'m>,
                          p: &ObjectPropertyExpression,
                          a: usize,
                          b: usize|
         -> Result<bool, Error> {
            let (name, edge) = match p {
                ObjectPropertyExpression::Property(op) => (op.as_str(), (a, b)),
                ObjectPropertyExpression::InverseOf(op) => (op.as_str(), (b, a)),
            };
            if !sets.contains_key(name) {
                kept.grow(
                    name.len() + size_of::<(String, FxHashSet<(usize, usize)>)>() + 24,
                    s.limits,
                )?;
                sets.insert(name.to_owned(), FxHashSet::default());
            }
            let set = sets.get_mut(name).expect("inserted above");
            if set.contains(&edge) {
                Ok(false)
            } else {
                kept.grow(size_of::<(usize, usize)>() + 16, s.limits)?;
                set.insert(edge);
                Ok(true)
            }
        };
        for (p, a, b) in raw_obj {
            if !s.spend(1)? {
                return Ok(None);
            }
            insert_ope(&mut obj_edge_sets, &mut kept_held, &p, a, b)?;
        }

        let mut changed = true;
        let mut rounds = 0usize;
        while changed && rounds < 32 {
            changed = false;
            rounds += 1;
            if !s.spend(1)? {
                return Ok(None);
            }
            // SameIndividual propagation across object edges
            let mut same_classes: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            for i in 0..n {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let mut r = i;
                while same_parent[r] != r {
                    r = same_parent[r];
                }
                same_classes.entry(r).or_default().push(i);
            }
            if same_classes.values().any(|g| g.len() > 1) {
                let mut extra_held = Held::new(s.meter);
                let mut extra: Vec<(String, usize, usize)> = Vec::new();
                for (p, set) in &obj_edge_sets {
                    for &(a, b) in set {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        let mut ra = a;
                        while same_parent[ra] != ra {
                            ra = same_parent[ra];
                        }
                        let mut rb = b;
                        while same_parent[rb] != rb {
                            rb = same_parent[rb];
                        }
                        for &a2 in &same_classes[&ra] {
                            for &b2 in &same_classes[&rb] {
                                if !s.spend(1)? {
                                    return Ok(None);
                                }
                                if !set.contains(&(a2, b2)) {
                                    extra_held.grow(p.len(), s.limits)?;
                                    extra_held.push(&mut extra, (p.clone(), a2, b2), s.limits)?;
                                }
                            }
                        }
                    }
                }
                for (p, a, b) in extra {
                    let set = obj_edge_sets.entry(p).or_default();
                    if !set.contains(&(a, b)) {
                        kept_held.grow(size_of::<(usize, usize)>() + 16, s.limits)?;
                        set.insert((a, b));
                        changed = true;
                    }
                }
            }
            // SubObjectPropertyOf / Inverse / Symmetric
            {
                let mut extra_held = Held::new(s.meter);
                let mut extra_ope: Vec<(ObjectPropertyExpression, usize, usize)> = Vec::new();
                for (sub, sup) in &sub_op {
                    let pairs = ope_pairs(&obj_edge_sets, sub);
                    extra_held.grow(vec_bytes(&pairs), s.limits)?;
                    for (a, b) in pairs {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        extra_held.grow(sup.named().as_str().len(), s.limits)?;
                        extra_held.push(&mut extra_ope, (sup.clone(), a, b), s.limits)?;
                    }
                }
                for (p, a, b) in extra_ope {
                    changed |= insert_ope(&mut obj_edge_sets, &mut kept_held, &p, a, b)?;
                }
            }
            // TransitiveObjectProperty
            {
                let mut extra_held = Held::new(s.meter);
                let mut extra_tr: Vec<(ObjectPropertyExpression, usize, usize)> = Vec::new();
                for p in &transitive_op {
                    let pairs = ope_pairs(&obj_edge_sets, p);
                    extra_held.grow(vec_bytes(&pairs), s.limits)?;
                    for &(a, b) in &pairs {
                        for &(c, d) in &pairs {
                            if !s.spend(1)? {
                                return Ok(None);
                            }
                            if b == c {
                                extra_held.grow(p.named().as_str().len(), s.limits)?;
                                extra_held.push(&mut extra_tr, (p.clone(), a, d), s.limits)?;
                            }
                        }
                    }
                }
                for (p, a, b) in extra_tr {
                    changed |= insert_ope(&mut obj_edge_sets, &mut kept_held, &p, a, b)?;
                }
            }
            // Property chains
            {
                let mut extra_held = Held::new(s.meter);
                let mut extra_ch: Vec<(ObjectPropertyExpression, usize, usize)> = Vec::new();
                for (chain, sup) in &chains {
                    if chain.is_empty() {
                        continue;
                    }
                    let mut cur = ope_pairs(&obj_edge_sets, &chain[0]);
                    extra_held.grow(vec_bytes(&cur), s.limits)?;
                    for step in &chain[1..] {
                        let next_pairs = ope_pairs(&obj_edge_sets, step);
                        extra_held.grow(vec_bytes(&next_pairs), s.limits)?;
                        let mut joined = Vec::new();
                        for &(a, b) in &cur {
                            for &(c, d) in &next_pairs {
                                if !s.spend(1)? {
                                    return Ok(None);
                                }
                                if b == c {
                                    extra_held.push(&mut joined, (a, d), s.limits)?;
                                }
                            }
                        }
                        joined.sort_unstable();
                        joined.dedup();
                        cur = joined;
                        if cur.is_empty() {
                            break;
                        }
                    }
                    for (a, b) in cur {
                        extra_held.grow(sup.named().as_str().len(), s.limits)?;
                        extra_held.push(&mut extra_ch, (sup.clone(), a, b), s.limits)?;
                    }
                }
                for (p, a, b) in extra_ch {
                    changed |= insert_ope(&mut obj_edge_sets, &mut kept_held, &p, a, b)?;
                }
            }
            // Functional / InverseFunctional object properties merge targets/sources
            for p in &functional_op {
                let pairs = ope_pairs(&obj_edge_sets, p);
                let mut first_target: FxHashMap<usize, usize> = FxHashMap::default();
                for (a, b) in pairs {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if let Some(&prev) = first_target.get(&a) {
                        changed |= Self::union(&mut same_parent, prev, b);
                    } else {
                        first_target.insert(a, b);
                    }
                }
            }
            for p in &inv_functional_op {
                let pairs = ope_pairs(&obj_edge_sets, p);
                let mut first_source: FxHashMap<usize, usize> = FxHashMap::default();
                for (a, b) in pairs {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if let Some(&prev) = first_source.get(&b) {
                        changed |= Self::union(&mut same_parent, prev, a);
                    } else {
                        first_source.insert(b, a);
                    }
                }
            }
        }

        let mut obj_edges: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
        for (p, set) in &obj_edge_sets {
            if !s.spend(1)? {
                return Ok(None);
            }
            kept_held.grow(
                p.len()
                    + set.len().saturating_mul(size_of::<(usize, usize)>())
                    + size_of::<(String, Vec<(usize, usize)>)>()
                    + 64,
                s.limits,
            )?;
            let mut v: Vec<(usize, usize)> = set.iter().copied().collect();
            v.sort_unstable();
            obj_edges.insert(p.clone(), v);
        }

        // Data property closure under SameIndividual and SubDataPropertyOf
        let mut data_map: BTreeMap<String, Vec<(usize, Literal)>> = BTreeMap::new();
        for (dp, a, l) in raw_data {
            if !s.spend(1)? {
                return Ok(None);
            }
            if !data_map.contains_key(&dp) {
                kept_held.grow(
                    dp.len() + size_of::<(String, Vec<(usize, Literal)>)>() + 64,
                    s.limits,
                )?;
            }
            kept_held.grow(size_of::<(usize, Literal)>() + literal_bytes(&l), s.limits)?;
            data_map.entry(dp).or_default().push((a, l));
        }
        let mut dp_changed = true;
        let mut dp_rounds = 0usize;
        while dp_changed && dp_rounds < 16 {
            dp_changed = false;
            dp_rounds += 1;
            let mut extra_held = Held::new(s.meter);
            let mut extra = Vec::new();
            for (sub, sup) in &sub_dp {
                if let Some(entries) = data_map.get(sub) {
                    for (a, l) in entries {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        extra_held.grow(sup.len() + literal_bytes(l), s.limits)?;
                        extra_held.push(&mut extra, (sup.clone(), *a, l.clone()), s.limits)?;
                    }
                }
            }
            for (dp, a, l) in extra {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if !data_map.contains_key(&dp) {
                    kept_held.grow(
                        dp.len() + size_of::<(String, Vec<(usize, Literal)>)>() + 64,
                        s.limits,
                    )?;
                }
                let vec = data_map.entry(dp).or_default();
                let mut dup = false;
                for (u, x) in vec.iter() {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if *u == a && x == &l {
                        dup = true;
                        break;
                    }
                }
                if !dup {
                    kept_held.grow(size_of::<(usize, Literal)>() + literal_bytes(&l), s.limits)?;
                    vec.push((a, l));
                    dp_changed = true;
                }
            }
        }
        // Propagate SameIndividual across data edges
        let mut same_groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for i in 0..n {
            if !s.spend(1)? {
                return Ok(None);
            }
            let mut r = i;
            while same_parent[r] != r {
                r = same_parent[r];
            }
            same_groups.entry(r).or_default().push(i);
        }
        if same_groups.values().any(|g| g.len() > 1) {
            // Propagate entailed named types across final equality aliases.
            for g in same_groups.values() {
                if g.len() <= 1 {
                    continue;
                }
                let mut merged_held = Held::new(s.meter);
                let mut merged: Vec<String> = Vec::new();
                for &u in g {
                    for c in &types[u] {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        merged_held.grow(c.len(), s.limits)?;
                        merged_held.push(&mut merged, c.clone(), s.limits)?;
                    }
                }
                sort(&mut merged, s.limits)?;
                merged.dedup();
                for &u in g {
                    let mut grew = false;
                    for c in &merged {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        if !type_sets[u].contains(c.as_str()) {
                            kept_held.insert_set_with(
                                &mut type_sets[u],
                                c.len(),
                                s.limits,
                                || c.clone(),
                            )?;
                            kept_held.grow(c.len(), s.limits)?;
                            kept_held.push(&mut types[u], c.clone(), s.limits)?;
                            grew = true;
                        }
                    }
                    if grew {
                        sort(&mut types[u], s.limits)?;
                    }
                }
            }
            for vec in data_map.values_mut() {
                let mut snap_held = Held::new(s.meter);
                let snap_bytes: usize = vec
                    .iter()
                    .map(|(_, l)| size_of::<(usize, Literal)>() + literal_bytes(l))
                    .sum();
                snap_held.grow(snap_bytes, s.limits)?;
                let snapshot = vec.clone();
                for (a, l) in snapshot {
                    let mut r = a;
                    while same_parent[r] != r {
                        r = same_parent[r];
                    }
                    for &a2 in &same_groups[&r] {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        let mut dup = false;
                        for (u, x) in vec.iter() {
                            if !s.spend(1)? {
                                return Ok(None);
                            }
                            if *u == a2 && x == &l {
                                dup = true;
                                break;
                            }
                        }
                        if !dup {
                            kept_held.grow(
                                size_of::<(usize, Literal)>() + literal_bytes(&l),
                                s.limits,
                            )?;
                            vec.push((a2, l.clone()));
                        }
                    }
                }
            }
        }
        for vec in data_map.values_mut() {
            vec.sort();
            vec.dedup();
        }

        // Build inverted postings for `DifferentIndividuals` groups on canonical representatives
        // AFTER all final equality unions have settled.
        let mut diff_ind_groups: Vec<Vec<u32>> = Vec::new();
        if !raw_diff_groups.is_empty() {
            kept_held.grow(n.saturating_mul(size_of::<Vec<u32>>()), s.limits)?;
            diff_ind_groups = vec![Vec::new(); n];
            let mut next_ind_gid: u32 = 0;
            let mut reps_held = Held::new(s.meter);
            let mut reps: Vec<usize> = Vec::new();
            for group in raw_diff_groups {
                reps.clear();
                for id in group {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    let mut r = id;
                    while same_parent[r] != r {
                        r = same_parent[r];
                    }
                    reps_held.push(&mut reps, r, s.limits)?;
                }
                sort(&mut reps, s.limits)?;
                reps.dedup();
                if reps.len() < 2 {
                    continue;
                }
                let gid = next_ind_gid;
                next_ind_gid = next_ind_gid.checked_add(1).ok_or(Error::Memory {
                    used: usize::MAX,
                    limit: s.limits.max_memory.unwrap_or(usize::MAX),
                })?;
                for &rep in &reps {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    kept_held.push(&mut diff_ind_groups[rep], gid, s.limits)?;
                }
            }
            drop(reps);
            drop(reps_held);
        }

        let Some(data_ranges) =
            work_result(DataRangeCache::new(Defs::from_non_reserved(def_map), s))?
        else {
            return Ok(None);
        };
        let data_ranges = RefCell::new(data_ranges);
        drop(build_held);

        Ok(Some(Facts {
            inds,
            ind_idx,
            types,
            type_sets,
            disjoint_class_groups,
            same_parent,
            diff_ind_groups,
            obj_edges,
            obj_edge_sets,
            data_edges: data_map,
            functional_dp,
            op_domains,
            op_ranges,
            dp_domains,
            one_of_equiv,
            data_ranges,
            _held: kept_held,
        }))
    }
}

fn ope_pairs(
    sets: &FxHashMap<String, FxHashSet<(usize, usize)>>,
    p: &ObjectPropertyExpression,
) -> Vec<(usize, usize)> {
    match p {
        ObjectPropertyExpression::Property(op) => sets
            .get(op.as_str())
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default(),
        ObjectPropertyExpression::InverseOf(op) => sets
            .get(op.as_str())
            .map(|s| s.iter().map(|&(a, b)| (b, a)).collect())
            .unwrap_or_default(),
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_rhs_value_implications(
    cls: &str,
    ce: &C,
    ind_idx: &FxHashMap<&str, usize>,
    has_val: &mut Vec<(String, ObjectPropertyExpression, usize)>,
    data_val: &mut Vec<(String, String, Literal)>,
    has_self: &mut Vec<(String, ObjectPropertyExpression)>,
    held: &mut Held<'_>,
    limits: &Limits,
) -> Result<(), Error> {
    match ce {
        C::ObjectIntersectionOf(cs) => {
            for c in cs {
                collect_rhs_value_implications(
                    cls, c, ind_idx, has_val, data_val, has_self, held, limits,
                )?;
            }
        }
        C::ObjectHasValue(p, Individual::Named(n)) => {
            if let Some(&idx) = ind_idx.get(n.as_str()) {
                held.grow(cls.len() + p.named().as_str().len(), limits)?;
                held.push(has_val, (cls.to_owned(), p.clone(), idx), limits)?;
            }
        }
        C::DataHasValue(dp, lit) => {
            held.grow(cls.len() + dp.as_str().len() + literal_bytes(lit), limits)?;
            held.push(
                data_val,
                (cls.to_owned(), dp.as_str().to_owned(), lit.clone()),
                limits,
            )?;
        }
        C::ObjectHasSelf(p) => {
            held.grow(cls.len() + p.named().as_str().len(), limits)?;
            held.push(has_self, (cls.to_owned(), p.clone()), limits)?;
        }
        _ => {}
    }
    Ok(())
}

// ------------------------------------------------------------------ Stage 3: forward chaining join ------

struct BoundData<'a> {
    value: std::borrow::Cow<'a, Literal>,
    // A borrowed fact already has a grant. Computed values keep theirs until unbound.
    _held: Held<'a>,
}

#[derive(Default)]
struct Binding<'a> {
    ind: FxHashMap<&'a str, usize>,
    data: FxHashMap<&'a str, BoundData<'a>>,
}

fn resolve_iarg(arg: &SwrlIArg, binding: &Binding<'_>, facts: &Facts<'_, '_>) -> Option<usize> {
    match arg {
        SwrlIArg::Variable(v) => binding.ind.get(v.as_str()).copied(),
        SwrlIArg::Individual(Individual::Named(n)) => facts.ind_idx.get(n.as_str()).copied(),
        SwrlIArg::Individual(Individual::Anonymous(_)) => None,
    }
}

fn resolve_darg<'a>(arg: &'a SwrlDArg, binding: &'a Binding<'_>) -> Option<&'a Literal> {
    match arg {
        SwrlDArg::Variable(v) => binding.data.get(v.as_str()).map(|d| d.value.as_ref()),
        SwrlDArg::Literal(l) => Some(l),
    }
}

/// All three evaluation sites borrow their arguments. The argument slots and
/// conversion scratch die here. A newly bound result carries its own grant.
fn eval_builtin<'m>(
    bi: &Iri,
    args: &[SwrlDArg],
    binding: &Binding<'_>,
    s: &Scratch<'m>,
) -> Result<Option<(builtins::EvalResult, Held<'m>)>, Error> {
    let mut temporary = Held::new(s.meter);
    let mut refs = Vec::new();
    let mut scratch_bytes = 0usize;
    for arg in args {
        if !s.spend(1)? {
            return Ok(None);
        }
        let value = resolve_darg(arg, binding);
        if let Some(lit) = value {
            if !s.spend(literal_payload(lit))? {
                return Ok(None);
            }
            scratch_bytes = scratch_bytes.saturating_add(builtins::value_scratch(lit, s.limits)?);
        }
        temporary.push(&mut refs, value, s.limits)?;
    }
    temporary.grow(scratch_bytes.saturating_mul(2), s.limits)?;
    let mut grant = Held::new(s.meter);
    Ok(
        work_result(builtins::evaluate(bi.as_str(), &refs, s, &mut grant))?
            .map(|result| (result, grant)),
    )
}

/// One suspended scan. Only variables introduced by this frame are undone on resumption.
struct JoinFrame<'a> {
    atom: usize,
    next: Option<usize>,
    ind: [Option<&'a str>; 2],
    data: Option<&'a str>,
}

enum JoinStep {
    Matched,
    Exhausted,
    Stopped,
}

impl<'a> JoinFrame<'a> {
    fn bind_ind(
        &mut self,
        slot: usize,
        arg: &'a SwrlIArg,
        i: usize,
        binding: &mut Binding<'a>,
        held: &mut Held<'_>,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        if let SwrlIArg::Variable(v) = arg
            && !binding.ind.contains_key(v.as_str())
        {
            held.insert_map_with(&mut binding.ind, 0, s.limits, || (v.as_str(), i))?;
            self.ind[slot] = Some(v.as_str());
        }
        Ok(())
    }

    fn advance(
        &mut self,
        atom: &'a SwrlAtom,
        binding: &mut Binding<'a>,
        facts: &'a Facts<'_, '_>,
        held: &mut Held<'_>,
        s: &Scratch<'a>,
    ) -> Result<JoinStep, Error> {
        use JoinStep::*;
        for slot in &mut self.ind {
            if let Some(v) = slot.take() {
                binding.ind.remove(v);
            }
        }
        if let Some(v) = self.data.take() {
            binding.data.remove(v);
        }
        let Some(start) = self.next.take() else {
            return Ok(Exhausted);
        };
        let check = |pass| match pass {
            Some(true) => Matched,
            Some(false) => Exhausted,
            None => Stopped,
        };
        match atom {
            SwrlAtom::ClassAtom(ce, a) => {
                if let Some(i) = resolve_iarg(a, binding, facts) {
                    return Ok(check(facts.has_class_expr(i, ce, s)?));
                }
                if matches!(a, SwrlIArg::Variable(_)) {
                    for i in start..facts.inds.len() {
                        match facts.has_class_expr(i, ce, s)? {
                            Some(true) => {
                                self.bind_ind(0, a, i, binding, held, s)?;
                                self.next = Some(i + 1);
                                return Ok(Matched);
                            }
                            None => return Ok(Stopped),
                            Some(false) => {}
                        }
                    }
                }
            }
            SwrlAtom::ObjectPropertyAtom(p, a, b) => {
                let x = resolve_iarg(a, binding, facts);
                let y = resolve_iarg(b, binding, facts);
                if let (Some(i), Some(j)) = (x, y) {
                    return Ok(check(Some(facts.has_obj_edge(p, i, j))));
                }
                // Scan physical edges in subject order, including for inverse properties.
                let (a, b, x, y) = if matches!(p, ObjectPropertyExpression::InverseOf(_)) {
                    (b, a, y, x)
                } else {
                    (a, b, x, y)
                };
                if (x.is_none() && !matches!(a, SwrlIArg::Variable(_)))
                    || (y.is_none() && !matches!(b, SwrlIArg::Variable(_)))
                {
                    return Ok(Exhausted);
                }
                let Some(edges) = facts.obj_edges.get(p.named().as_str()) else {
                    return Ok(Exhausted);
                };
                let start = match (start, x) {
                    (0, Some(i)) => edges.partition_point(|&(u, _)| u < i),
                    _ => start,
                };
                for (pos, &(i, j)) in edges.iter().enumerate().skip(start) {
                    if !s.spend(1)? {
                        return Ok(Stopped);
                    }
                    if x.is_some_and(|v| v != i) {
                        break;
                    }
                    if y.is_some_and(|v| v != j) || (a == b && i != j) {
                        continue;
                    }
                    self.bind_ind(0, a, i, binding, held, s)?;
                    self.bind_ind(1, b, j, binding, held, s)?;
                    self.next = Some(pos + 1);
                    return Ok(Matched);
                }
            }
            SwrlAtom::DataPropertyAtom(p, a, b) => {
                let x = resolve_iarg(a, binding, facts);
                let y = resolve_darg(b, binding);
                if let (Some(i), Some(lit)) = (x, y) {
                    return Ok(check(facts.has_data_edge(p.as_str(), i, lit, s)?));
                }
                if x.is_none() && !matches!(a, SwrlIArg::Variable(_)) {
                    return Ok(Exhausted);
                }
                let Some(edges) = facts.data_edges.get(p.as_str()) else {
                    return Ok(Exhausted);
                };
                for (pos, (i, lit)) in edges.iter().enumerate().skip(start) {
                    if !s.spend(1)? {
                        return Ok(Stopped);
                    }
                    if x.is_some_and(|v| v != *i) {
                        continue;
                    }
                    if let Some(value) = y
                        && builtins::metered_eq(lit, value, s)? != Some(true)
                    {
                        continue;
                    }
                    let bind_value = y.is_none();
                    self.bind_ind(0, a, *i, binding, held, s)?;
                    if bind_value && let SwrlDArg::Variable(v) = b {
                        held.insert_map_with(&mut binding.data, 0, s.limits, || {
                            (
                                v.as_str(),
                                BoundData {
                                    value: std::borrow::Cow::Borrowed(lit),
                                    _held: Held::new(s.meter),
                                },
                            )
                        })?;
                        self.data = Some(v.as_str());
                    }
                    self.next = Some(pos + 1);
                    return Ok(Matched);
                }
            }
            SwrlAtom::SameIndividualAtom(a, b) | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                let x = resolve_iarg(a, binding, facts);
                let y = resolve_iarg(b, binding, facts);
                if (x.is_none() && !matches!(a, SwrlIArg::Variable(_)))
                    || (y.is_none() && !matches!(b, SwrlIArg::Variable(_)))
                {
                    return Ok(Exhausted);
                }
                let rows = if x.is_some() { 1 } else { facts.inds.len() };
                let cols = if y.is_some() { 1 } else { facts.inds.len() };
                let Some(count) = rows.checked_mul(cols) else {
                    return Ok(Stopped);
                };
                for pos in start..count {
                    if !s.spend(1)? {
                        return Ok(Stopped);
                    }
                    let i = x.unwrap_or(pos / cols);
                    let j = y.unwrap_or(pos % cols);
                    if a == b && i != j {
                        continue;
                    }
                    let matches = if matches!(atom, SwrlAtom::SameIndividualAtom(..)) {
                        facts.same(i, j)
                    } else if let Some(diff) = facts.diff(i, j, s)? {
                        diff
                    } else {
                        return Ok(Stopped);
                    };
                    if matches {
                        self.bind_ind(0, a, i, binding, held, s)?;
                        self.bind_ind(1, b, j, binding, held, s)?;
                        self.next = Some(pos + 1);
                        return Ok(Matched);
                    }
                }
            }
            SwrlAtom::DataRangeAtom(dr, a) => {
                if let Some(lit) = resolve_darg(a, binding)
                    && facts.eval_data_range(dr, lit, s)? == Some(true)
                {
                    return Ok(Matched);
                }
            }
            SwrlAtom::BuiltInAtom(bi, args) => {
                let Some((result, grant)) = eval_builtin(bi, args, binding, s)? else {
                    return Ok(Stopped);
                };
                match result {
                    builtins::EvalResult::True => return Ok(Matched),
                    builtins::EvalResult::BindFirst(val) => {
                        if let Some(SwrlDArg::Variable(v)) = args.first() {
                            held.insert_map_with(&mut binding.data, 0, s.limits, || {
                                (
                                    v.as_str(),
                                    BoundData {
                                        value: std::borrow::Cow::Owned(val),
                                        _held: grant,
                                    },
                                )
                            })?;
                            self.data = Some(v.as_str());
                            return Ok(Matched);
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(Exhausted)
    }
}

/// Depth-first selectivity-ordered join. The heap stack retains one cursor per
/// selected atom, independent of the number of candidate matches.
fn eval_rule_forward(
    rule: &DlSafeRule,
    facts: &Facts<'_, '_>,
    s: &Scratch<'_>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    max_out: usize,
) -> Result<bool, Error> {
    let mut held = Held::new(s.meter);
    let mut binding = Binding::default();
    let mut remaining = Vec::new();
    let mut stack = Vec::new();
    for idx in 0..rule.body.len() {
        if !s.spend(1)? {
            return Ok(false);
        }
        held.push(&mut remaining, idx, s.limits)?;
    }
    loop {
        if !s.spend(1)? || out.len() >= max_out {
            return Ok(false);
        }
        if remaining.is_empty() {
            if !emit_head(rule, &binding, facts, s, out, out_held, max_out)? {
                return Ok(false);
            }
        } else {
            let mut best = (u8::MAX, usize::MAX);
            let mut best_pos = 0;
            for (pos, &idx) in remaining.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(false);
                }
                let Some(key) = atom_priority(&rule.body[idx], &binding, facts, s)? else {
                    return Ok(false);
                };
                if key < best {
                    best = key;
                    best_pos = pos;
                    if key == (0, 0) {
                        break;
                    }
                }
            }
            held.push(
                &mut stack,
                JoinFrame {
                    atom: remaining.swap_remove(best_pos),
                    next: Some(0),
                    ind: [None; 2],
                    data: None,
                },
                s.limits,
            )?;
        }
        loop {
            let Some(frame) = stack.last_mut() else {
                return Ok(true);
            };
            if !s.spend(1)? {
                return Ok(false);
            }
            match frame.advance(&rule.body[frame.atom], &mut binding, facts, &mut held, s)? {
                JoinStep::Matched => break,
                JoinStep::Stopped => return Ok(false),
                JoinStep::Exhausted => {
                    remaining.push(frame.atom);
                    stack.pop();
                }
            }
        }
    }
}

fn atom_priority(
    atom: &SwrlAtom,
    binding: &Binding<'_>,
    facts: &Facts<'_, '_>,
    s: &Scratch<'_>,
) -> Result<Option<(u8, usize)>, Error> {
    let i_bound = |a: &SwrlIArg| match a {
        SwrlIArg::Variable(v) => binding.ind.contains_key(v.as_str()),
        SwrlIArg::Individual(_) => true,
    };
    let d_bound = |a: &SwrlDArg| match a {
        SwrlDArg::Variable(v) => binding.data.contains_key(v.as_str()),
        SwrlDArg::Literal(_) => true,
    };
    Ok(Some(match atom {
        SwrlAtom::ClassAtom(_, a) if i_bound(a) => (0, 0),
        SwrlAtom::ObjectPropertyAtom(_, a, b) if i_bound(a) && i_bound(b) => (0, 1),
        SwrlAtom::DataPropertyAtom(_, a, b) if i_bound(a) && d_bound(b) => (0, 2),
        SwrlAtom::SameIndividualAtom(a, b) | SwrlAtom::DifferentIndividualsAtom(a, b)
            if i_bound(a) && i_bound(b) =>
        {
            (0, 3)
        }
        SwrlAtom::DataRangeAtom(_, a) if d_bound(a) => (0, 4),
        SwrlAtom::BuiltInAtom(bi, args) => {
            for a in args.iter().skip(1) {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if !d_bound(a) {
                    return Ok(Some((7, usize::MAX)));
                }
            }
            if args.first().is_some_and(d_bound) {
                (0, 5)
            } else if args.len() >= 2 && builtins::binds_first(bi.as_str()) {
                (1, 0)
            } else {
                (7, usize::MAX)
            }
        }
        // Object/Data property atoms with 1 bound end are very selective.
        SwrlAtom::ObjectPropertyAtom(p, a, b) if i_bound(a) || i_bound(b) => {
            let sz = facts.obj_edges.get(p.named().as_str()).map_or(0, Vec::len);
            (2, sz)
        }
        SwrlAtom::DataPropertyAtom(p, a, _) if i_bound(a) => {
            let sz = facts.data_edges.get(p.as_str()).map_or(0, Vec::len);
            (2, sz)
        }
        // SameIndividual with 1 bound variable narrows to its equivalence class.
        SwrlAtom::SameIndividualAtom(a, b) if i_bound(a) || i_bound(b) => (2, 1),
        // Unbound ObjectProperty / DataProperty edges
        SwrlAtom::ObjectPropertyAtom(p, _, _) => {
            let sz = facts.obj_edges.get(p.named().as_str()).map_or(0, Vec::len);
            (3, sz)
        }
        SwrlAtom::DataPropertyAtom(p, _, _) => {
            let sz = facts.data_edges.get(p.as_str()).map_or(0, Vec::len);
            (3, sz)
        }
        SwrlAtom::ClassAtom(_, _) => (4, facts.inds.len()),
        SwrlAtom::SameIndividualAtom(..) => (5, facts.inds.len()),
        SwrlAtom::DifferentIndividualsAtom(..) => (6, facts.inds.len()),
        SwrlAtom::DataRangeAtom(..) => (7, usize::MAX),
    }))
}

#[allow(clippy::too_many_arguments)]
fn emit_head<'a>(
    rule: &'a DlSafeRule,
    binding: &Binding<'a>,
    facts: &Facts<'_, '_>,
    s: &Scratch<'_>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    max_out: usize,
) -> Result<bool, Error> {
    if out.len() >= max_out {
        return Ok(false);
    }
    if rule.head.is_empty() {
        let ax = match facts.inds.first() {
            Some(anchor) => K::ClassAssertion(nothing(), Individual::Named(anchor.clone())),
            None => K::SubClassOf(thing(), nothing()),
        };
        out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
        out_held.push(out, ax, s.limits)?;
        return Ok(out.len() < max_out);
    }
    for atom in &rule.head {
        if !s.spend(1)? || out.len() >= max_out {
            return Ok(false);
        }
        match atom {
            SwrlAtom::ClassAtom(ce, a) => {
                let Some(ia) = resolve_iarg(a, binding, facts) else {
                    continue;
                };
                match facts.has_class_expr(ia, ce, s)? {
                    Some(true) => {}
                    Some(false) => {
                        let ax = K::ClassAssertion(
                            ce.clone(),
                            Individual::Named(facts.inds[ia].clone()),
                        );
                        out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
                        out_held.push(out, ax, s.limits)?;
                    }
                    None => return Ok(false),
                }
            }
            SwrlAtom::ObjectPropertyAtom(p, a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    continue;
                };
                if !facts.has_obj_edge(p, i1, i2) {
                    let ax = K::ObjectPropertyAssertion(
                        p.clone(),
                        Individual::Named(facts.inds[i1].clone()),
                        Individual::Named(facts.inds[i2].clone()),
                    );
                    out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
                    out_held.push(out, ax, s.limits)?;
                }
            }
            SwrlAtom::DataPropertyAtom(dp, a1, a2) => {
                let (Some(i1), Some(lit)) =
                    (resolve_iarg(a1, binding, facts), resolve_darg(a2, binding))
                else {
                    continue;
                };
                match facts.has_data_edge(dp.as_str(), i1, lit, s)? {
                    Some(true) => {}
                    Some(false) => {
                        push_data_head(dp, &facts.inds[i1], lit, out, out_held, s)?;
                    }
                    None => return Ok(false),
                }
            }
            SwrlAtom::SameIndividualAtom(a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    continue;
                };
                if !facts.same(i1, i2) {
                    let mut set = BTreeSet::new();
                    set.insert(Individual::Named(facts.inds[i1].clone()));
                    set.insert(Individual::Named(facts.inds[i2].clone()));
                    let ax = K::SameIndividual(set);
                    out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
                    out_held.push(out, ax, s.limits)?;
                }
            }
            SwrlAtom::DifferentIndividualsAtom(a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    continue;
                };
                match facts.diff(i1, i2, s)? {
                    Some(true) => {}
                    Some(false) => {
                        let ms = Multiset::from(vec![
                            Individual::Named(facts.inds[i1].clone()),
                            Individual::Named(facts.inds[i2].clone()),
                        ]);
                        let ax = K::DifferentIndividuals(ms);
                        out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
                        out_held.push(out, ax, s.limits)?;
                    }
                    None => return Ok(false),
                }
            }
            SwrlAtom::DataRangeAtom(dr, a) => {
                if let Some(lit) = resolve_darg(a, binding)
                    && facts.eval_data_range(dr, lit, s)? == Some(false)
                {
                    let ax = match facts.inds.first() {
                        Some(anchor) => {
                            K::ClassAssertion(nothing(), Individual::Named(anchor.clone()))
                        }
                        None => K::SubClassOf(thing(), nothing()),
                    };
                    out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
                    out_held.push(out, ax, s.limits)?;
                }
            }
            SwrlAtom::BuiltInAtom(..) => {}
        }
    }
    Ok(out.len() < max_out)
}

fn push_data_head(
    dp: &DataProperty,
    ind: &NamedIndividual,
    lit: &Literal,
    out: &mut Vec<K>,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<(), Error> {
    let bytes = data_value_heap(dp, lit).saturating_add(ind.as_str().len());
    held.push_with(out, bytes, s.limits, || {
        K::DataPropertyAssertion(dp.clone(), Individual::Named(ind.clone()), lit.clone())
    })
}

// ------------------------------------------------------------------ Stage 4: exact OWL 2 DL grounding ------

/// A ground SWRL condition reduced to `(subject_ind_idx, class_expression)`.
enum GroundAtom {
    /// Holds unconditionally in every model of `L`.
    True,
    /// Violated unconditionally in every model of `L`.
    False,
    /// Holds iff `inds[ind] ∈ ce`.
    Cond(usize, C),
}

/// Evaluates whether a rule's data variables (if any) can be folded losslessly into
/// `DataSomeValuesFrom` on the individual variables, or if every data variable is
/// uniquely determined by a functional data property on the grounded individual.
#[derive(Clone)]
enum FoldedBodyAtom<'a> {
    Class(&'a C, &'a SwrlIArg),
    ObjProp(&'a ObjectPropertyExpression, &'a SwrlIArg, &'a SwrlIArg),
    DataVal(&'a DataProperty, &'a SwrlIArg, &'a Literal),
    DataExists(DataProperty, &'a SwrlIArg, DataRange),
    Same(&'a SwrlIArg, &'a SwrlIArg),
    Diff(&'a SwrlIArg, &'a SwrlIArg),
    GroundDataRange(&'a DataRange, &'a Literal),
    GroundBuiltIn(&'a Iri, &'a [SwrlDArg]),
}

/// Folds unary data variables in `rule.body` into exact OWL `DataSomeValuesFrom` atoms.
/// Returns `None` if the rule contains multi-variable data joins or data variables in the head
/// that cannot be folded without functional grounding.
fn fold_unary_data_vars<'a>(
    rule: &'a DlSafeRule,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<Option<Vec<FoldedBodyAtom<'a>>>, Error> {
    // Reject data variables in the head (those require functional grounding instead).
    for atom in &rule.head {
        if !s.spend(1)? {
            return Ok(None);
        }
        match atom {
            SwrlAtom::DataPropertyAtom(_, _, SwrlDArg::Variable(_))
            | SwrlAtom::DataRangeAtom(_, SwrlDArg::Variable(_))
            | SwrlAtom::BuiltInAtom(..) => return Ok(None),
            _ => {}
        }
    }
    // Count how many DataPropertyAtoms introduce each data variable.
    let mut dp_source: BTreeMap<&'a str, (&'a DataProperty, &'a SwrlIArg)> = BTreeMap::new();
    let mut extra_ranges: BTreeMap<&'a str, Vec<Cow<'a, R>>> = BTreeMap::new();
    let mut out = Vec::new();
    for atom in &rule.body {
        if !s.spend(1)? {
            return Ok(None);
        }
        match atom {
            SwrlAtom::DataPropertyAtom(dp, iarg, SwrlDArg::Variable(dv)) => {
                // If the same data variable appears in two DataPropertyAtoms, cannot fold as unary.
                let n = dp_source.len();
                held.grow(
                    dl_reduce::btree_map_bytes::<&str, (&DataProperty, &SwrlIArg)>(n + 1)
                        .saturating_sub(dl_reduce::btree_map_bytes::<
                            &str,
                            (&DataProperty, &SwrlIArg),
                        >(n)),
                    s.limits,
                )?;
                if dp_source.insert(dv.as_str(), (dp, iarg)).is_some() {
                    return Ok(None);
                }
            }
            SwrlAtom::DataPropertyAtom(dp, iarg, SwrlDArg::Literal(lit)) => {
                held.push(&mut out, FoldedBodyAtom::DataVal(dp, iarg, lit), s.limits)?;
            }
            SwrlAtom::DataRangeAtom(dr, SwrlDArg::Variable(dv)) => {
                rollup_push(&mut extra_ranges, dv.as_str(), Cow::Borrowed(dr), held, s)?;
            }
            SwrlAtom::DataRangeAtom(dr, SwrlDArg::Literal(lit)) => {
                held.push(&mut out, FoldedBodyAtom::GroundDataRange(dr, lit), s.limits)?;
            }
            SwrlAtom::BuiltInAtom(bi, args) => {
                let mut var_pos: Option<(usize, &'a str)> = None;
                let mut var_count = 0usize;
                for (idx, a) in args.iter().enumerate() {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if let SwrlDArg::Variable(v) = a {
                        var_count += 1;
                        var_pos = Some((idx, v.as_str()));
                    }
                }
                if var_count == 0 {
                    held.push(&mut out, FoldedBodyAtom::GroundBuiltIn(bi, args), s.limits)?;
                } else if var_count == 1 && args.len() == 2 {
                    let Some((vidx, vname)) = var_pos else {
                        return Ok(None);
                    };
                    let other_lit = match &args[1 - vidx] {
                        SwrlDArg::Literal(l) => l,
                        _ => return Ok(None),
                    };
                    let Some(dr) = builtins::unary_to_data_range(bi.as_str(), other_lit, held, s)?
                    else {
                        return Ok(None);
                    };
                    rollup_push(&mut extra_ranges, vname, Cow::Owned(dr), held, s)?;
                } else {
                    return Ok(None);
                }
            }
            SwrlAtom::ClassAtom(ce, a) => {
                held.push(&mut out, FoldedBodyAtom::Class(ce, a), s.limits)?
            }
            SwrlAtom::ObjectPropertyAtom(p, a, b) => {
                held.push(&mut out, FoldedBodyAtom::ObjProp(p, a, b), s.limits)?
            }
            SwrlAtom::SameIndividualAtom(a, b) => {
                held.push(&mut out, FoldedBodyAtom::Same(a, b), s.limits)?
            }
            SwrlAtom::DifferentIndividualsAtom(a, b) => {
                held.push(&mut out, FoldedBodyAtom::Diff(a, b), s.limits)?
            }
        }
    }
    // Every data variable mentioned in extra_ranges must have a DataPropertyAtom source.
    for dv in extra_ranges.keys() {
        if !s.spend(1)? || !dp_source.contains_key(dv) {
            return Ok(None);
        }
    }
    for (dv, (dp, iarg)) in dp_source {
        if !s.spend(1)? {
            return Ok(None);
        }
        let rs = extra_ranges.remove(dv).unwrap_or_default();
        let Some(dr) = work_result(intersect_drs(rs, held, s))? else {
            return Ok(None);
        };
        held.grow(dp.as_str().len(), s.limits)?;
        held.push(
            &mut out,
            FoldedBodyAtom::DataExists(dp.clone(), iarg, dr),
            s.limits,
        )?;
    }
    Ok(Some(out))
}

fn fresh_aux_property(rows: &[&K], s: &Scratch<'_>) -> Result<Option<ObjectProperty>, Error> {
    fresh_property_with_base(rows, AUX_LINK_BASE, s)
}

fn fresh_guard_property(rows: &[&K], s: &Scratch<'_>) -> Result<Option<ObjectProperty>, Error> {
    fresh_property_with_base(rows, NAMED_GUARD_BASE, s)
}

fn fresh_property_with_base<'a>(
    rows: &[&'a K],
    base: &str,
    s: &Scratch<'_>,
) -> Result<Option<ObjectProperty>, Error> {
    enum FreshStop {
        WorkDeclined,
        Err(Error),
    }

    let mut held = Held::new(s.meter);
    let mut used: BTreeSet<&'a str> = BTreeSet::new();
    let mut record = |iri: &'a str| -> Result<(), FreshStop> {
        match s.spend(1) {
            Ok(true) => {}
            Ok(false) => return Err(FreshStop::WorkDeclined),
            Err(e) => return Err(FreshStop::Err(e)),
        }
        if iri.starts_with(base) && !used.contains(iri) {
            let len = used.len();
            let delta = dl_reduce::btree_set_bytes::<&str>(len + 1)
                .saturating_sub(dl_reduce::btree_set_bytes::<&str>(len));
            if let Err(e) = held.grow(delta, s.limits) {
                return Err(FreshStop::Err(e));
            }
            used.insert(iri);
        }
        Ok(())
    };
    let scan = (|| -> Result<(), FreshStop> {
        for &ax in rows {
            match s.spend(1) {
                Ok(true) => {}
                Ok(false) => return Err(FreshStop::WorkDeclined),
                Err(e) => return Err(FreshStop::Err(e)),
            }
            visit_axiom_entities(ax, &mut |e| match e {
                EntityRef::Class(c) => record(c.as_str()),
                EntityRef::Datatype(d) => record(d),
                EntityRef::ObjectProperty(p) => record(p.as_str()),
                EntityRef::DataProperty(p) => record(p.as_str()),
                EntityRef::AnnotationProperty(p) => record(p.as_str()),
                EntityRef::NamedIndividual(n) => record(n.as_str()),
                EntityRef::AnonymousIndividual
                | EntityRef::OtherLeaf
                | EntityRef::SelfRestriction => Ok(()),
            })?;
            match ax {
                K::AnnotationAssertion(_, subj, val) => {
                    if let AnnotationSubject::Iri(i) = subj {
                        record(i.as_str())?;
                    }
                    match val {
                        AnnotationValue::Iri(i) => record(i.as_str())?,
                        AnnotationValue::Literal(l) => record(l.datatype())?,
                        AnnotationValue::Anonymous(_) => {}
                    }
                }
                K::AnnotationPropertyDomain(_, i) | K::AnnotationPropertyRange(_, i) => {
                    record(i.as_str())?;
                }
                K::DlSafeRule(r) => {
                    for atom in r.body.iter().chain(r.head.iter()) {
                        match atom {
                            SwrlAtom::BuiltInAtom(bi, args) => {
                                record(bi.as_str())?;
                                for a in args {
                                    match a {
                                        SwrlDArg::Variable(v) => record(v.as_str())?,
                                        SwrlDArg::Literal(l) => record(l.datatype())?,
                                    }
                                }
                            }
                            SwrlAtom::ClassAtom(_, a) => {
                                if let SwrlIArg::Variable(v) = a {
                                    record(v.as_str())?;
                                }
                            }
                            SwrlAtom::DataRangeAtom(_, a) => match a {
                                SwrlDArg::Variable(v) => record(v.as_str())?,
                                SwrlDArg::Literal(l) => record(l.datatype())?,
                            },
                            SwrlAtom::ObjectPropertyAtom(_, a, b)
                            | SwrlAtom::SameIndividualAtom(a, b)
                            | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                                if let SwrlIArg::Variable(v) = a {
                                    record(v.as_str())?;
                                }
                                if let SwrlIArg::Variable(v) = b {
                                    record(v.as_str())?;
                                }
                            }
                            SwrlAtom::DataPropertyAtom(_, a, b) => {
                                if let SwrlIArg::Variable(v) = a {
                                    record(v.as_str())?;
                                }
                                match b {
                                    SwrlDArg::Variable(v) => record(v.as_str())?,
                                    SwrlDArg::Literal(l) => record(l.datatype())?,
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    })();
    match scan {
        Ok(()) => {}
        Err(FreshStop::WorkDeclined) => return Ok(None),
        Err(FreshStop::Err(e)) => return Err(e),
    }
    let mut k = 0usize;
    loop {
        if !s.spend(1)? {
            return Ok(None);
        }
        let cand = format!("{base}{k}");
        if !used.contains(cand.as_str()) {
            return Ok(Some(ObjectProperty::new(cand)));
        }
        k += 1;
    }
}

type IndividualVariables<'a, 'm> = (Vec<&'a str>, Held<'m>);

fn individual_variables<'a, 'm>(
    rule: &'a DlSafeRule,
    s: &Scratch<'m>,
) -> Result<Option<IndividualVariables<'a, 'm>>, Error> {
    let mut tree = Held::new(s.meter);
    let mut names = BTreeSet::new();
    for atom in &rule.body {
        if !s.spend(1)? {
            return Ok(None);
        }
        if !matches!(atom, SwrlAtom::BuiltInAtom(..)) {
            for arg in ordinary_args(atom).0.into_iter().flatten() {
                if let SwrlIArg::Variable(v) = arg {
                    tree.insert_tree(&mut names, v.as_str(), s.limits)?;
                }
            }
        }
    }
    let mut held = Held::new(s.meter);
    held.grow(names.len().saturating_mul(size_of::<&str>()), s.limits)?;
    let mut vars = Vec::with_capacity(names.len());
    for name in names {
        if !s.spend(1)? {
            return Ok(None);
        }
        vars.push(name);
    }
    Ok(Some((vars, held)))
}

type IndividualDomains<'m> = (Vec<Vec<usize>>, Held<'m>);

/// Computes sound candidate named-individual domains for each individual variable of `rule`.
fn candidate_domains<'a, 'm>(
    vars: &[&'a str],
    body: &[FoldedBodyAtom<'a>],
    facts: &Facts<'_, '_>,
    s: &Scratch<'m>,
) -> Result<Option<IndividualDomains<'m>>, Error> {
    let Some((mut doms, held)) = all_domains(vars.len(), facts.inds.len(), s)? else {
        return Ok(None);
    };

    fn filter_by_class(
        doms: &mut [Vec<usize>],
        vars: &[&str],
        facts: &Facts<'_, '_>,
        v: &str,
        cls_iri: &str,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        let Ok(idx) = vars.binary_search(&v) else {
            return Ok(true);
        };
        if !s.spend(1 + doms[idx].len())? {
            return Ok(false);
        }
        let mut write = 0;
        for read in 0..doms[idx].len() {
            let a = doms[idx][read];
            let Some(disj) = facts.ind_disjoint_from_class(a, cls_iri, s)? else {
                return Ok(false);
            };
            if !disj {
                doms[idx][write] = a;
                write += 1;
            }
        }
        doms[idx].truncate(write);
        if let Some(one_of) = facts.one_of_equiv.get(cls_iri) {
            if !s.spend(1 + doms[idx].len().saturating_mul(one_of.len()))? {
                return Ok(false);
            }
            let mut write = 0;
            for read in 0..doms[idx].len() {
                let a = doms[idx][read];
                let mut keep = false;
                for &m in one_of {
                    match facts.diff(a, m, s)? {
                        Some(false) => {
                            keep = true;
                            break;
                        }
                        Some(true) => {}
                        None => return Ok(false),
                    }
                }
                if keep {
                    doms[idx][write] = a;
                    write += 1;
                }
            }
            doms[idx].truncate(write);
        }
        Ok(true)
    }

    for atom in body {
        if !s.spend(1)? {
            return Ok(None);
        }
        match atom {
            FoldedBodyAtom::Class(C::Class(c), SwrlIArg::Variable(v)) => {
                if !filter_by_class(&mut doms, vars, facts, v.as_str(), c.as_str(), s)? {
                    return Ok(None);
                }
            }
            FoldedBodyAtom::Class(C::ObjectOneOf(is), SwrlIArg::Variable(v)) => {
                if let Ok(idx) = vars.binary_search(&v.as_str()) {
                    let mut member_held = Held::new(s.meter);
                    member_held.grow(is.len().saturating_mul(size_of::<usize>()), s.limits)?;
                    let mut members = Vec::with_capacity(is.len());
                    for ind in is {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        if let Individual::Named(ni) = ind
                            && let Some(&idx) = facts.ind_idx.get(ni.as_str())
                        {
                            members.push(idx);
                        }
                    }
                    if members.len() == is.len() {
                        if !s.spend(1 + doms[idx].len().saturating_mul(members.len()))? {
                            return Ok(None);
                        }
                        let mut write = 0;
                        for read in 0..doms[idx].len() {
                            let a = doms[idx][read];
                            let mut keep = false;
                            for &m in &members {
                                match facts.diff(a, m, s)? {
                                    Some(false) => {
                                        keep = true;
                                        break;
                                    }
                                    Some(true) => {}
                                    None => return Ok(None),
                                }
                            }
                            if keep {
                                doms[idx][write] = a;
                                write += 1;
                            }
                        }
                        doms[idx].truncate(write);
                    }
                }
            }
            FoldedBodyAtom::ObjProp(ObjectPropertyExpression::Property(op), a1, a2) => {
                if let SwrlIArg::Variable(v) = a1
                    && let Some(ds) = facts.op_domains.get(op.as_str())
                {
                    for d in ds {
                        if !filter_by_class(&mut doms, vars, facts, v.as_str(), d, s)? {
                            return Ok(None);
                        }
                    }
                }
                if let SwrlIArg::Variable(v) = a2
                    && let Some(rs) = facts.op_ranges.get(op.as_str())
                {
                    for r in rs {
                        if !filter_by_class(&mut doms, vars, facts, v.as_str(), r, s)? {
                            return Ok(None);
                        }
                    }
                }
            }
            FoldedBodyAtom::DataVal(dp, SwrlIArg::Variable(v), _) => {
                if let Some(ds) = facts.dp_domains.get(dp.as_str()) {
                    for d in ds {
                        if !filter_by_class(&mut doms, vars, facts, v.as_str(), d, s)? {
                            return Ok(None);
                        }
                    }
                }
            }
            FoldedBodyAtom::DataExists(dp, SwrlIArg::Variable(v), _) => {
                if let Some(ds) = facts.dp_domains.get(dp.as_str()) {
                    for d in ds {
                        if !filter_by_class(&mut doms, vars, facts, v.as_str(), d, s)? {
                            return Ok(None);
                        }
                    }
                }
            }
            FoldedBodyAtom::Same(
                SwrlIArg::Variable(v),
                SwrlIArg::Individual(Individual::Named(ni)),
            )
            | FoldedBodyAtom::Same(
                SwrlIArg::Individual(Individual::Named(ni)),
                SwrlIArg::Variable(v),
            ) => {
                if let (Ok(idx), Some(&target)) = (
                    vars.binary_search(&v.as_str()),
                    facts.ind_idx.get(ni.as_str()),
                ) {
                    if !s.spend(1 + doms[idx].len())? {
                        return Ok(None);
                    }
                    let mut write = 0;
                    for read in 0..doms[idx].len() {
                        let a = doms[idx][read];
                        let Some(diff) = facts.diff(a, target, s)? else {
                            return Ok(None);
                        };
                        if !diff {
                            doms[idx][write] = a;
                            write += 1;
                        }
                    }
                    doms[idx].truncate(write);
                }
            }
            _ => {}
        }
    }
    Ok(Some((doms, held)))
}

fn all_domains<'m>(
    vars: usize,
    individuals: usize,
    s: &Scratch<'m>,
) -> Result<Option<IndividualDomains<'m>>, Error> {
    let mut held = Held::new(s.meter);
    let per_var =
        size_of::<Vec<usize>>().saturating_add(individuals.saturating_mul(size_of::<usize>()));
    held.grow(vars.saturating_mul(per_var), s.limits)?;
    if vars.saturating_mul(individuals.saturating_add(1))
        > SWRL_WORK_BUDGET.saturating_sub(s.work.get())
    {
        return Ok(None);
    }
    let mut domains = Vec::with_capacity(vars);
    for _ in 0..vars {
        if !s.spend(1)? {
            return Ok(None);
        }
        let mut domain = Vec::with_capacity(individuals);
        for i in 0..individuals {
            if !s.spend(1)? {
                return Ok(None);
            }
            domain.push(i);
        }
        domains.push(domain);
    }
    Ok(Some((domains, held)))
}

struct AuxLinks<'m> {
    pairs: BTreeSet<(usize, usize)>,
    held: Held<'m>,
}

/// Encodes all supported rules into exact, sound and complete pure OWL 2 DL axioms.
/// Returns `Ok(None)` if any rule cannot be losslessly grounded or exceeds budget.
fn ground_rules_exact<'m>(
    rules: &[&DlSafeRule],
    facts: &Facts<'_, '_>,
    aux: &ObjectProperty,
    s: &Scratch<'m>,
) -> Result<Option<(Vec<K>, Held<'m>)>, Error> {
    let mut out: Vec<K> = Vec::new();
    let mut out_held = Held::new(s.meter);
    let mut aux_links = AuxLinks {
        pairs: BTreeSet::new(),
        held: Held::new(s.meter),
    };

    for rule in rules {
        // First check if rule can be folded via unary data variables (exact for all open-world models).
        let mut body_held = Held::new(s.meter);
        let Some(folded_body) = fold_unary_data_vars(rule, &mut body_held, s)? else {
            drop(body_held);
            if !s.spend(1)? {
                return Ok(None);
            }
            // Check functional-data-property fallback: if every data variable in body is
            // bound by a FunctionalDataProperty with an asserted concrete literal for every
            // candidate grounding (or by a constant-input functional built-in), ground it
            // exactly; otherwise decline cleanly so open-world multi-variable data built-ins
            // are never unsoundly under-approximated.
            let Some((func_clauses, _func_held)) =
                ground_functional_data_rule(rule, facts, aux, &mut aux_links, s)?
            else {
                return Ok(None);
            };
            for ax in func_clauses {
                if out.len() >= MAX_GROUND_CLAUSES {
                    return Ok(None);
                }
                out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
                out_held.push(&mut out, ax, s.limits)?;
            }
            continue;
        };

        let Some((vars, _vars_held)) = individual_variables(rule, s)? else {
            return Ok(None);
        };
        let Some((doms, _domains_held)) = candidate_domains(&vars, &folded_body, facts, s)? else {
            return Ok(None);
        };
        if doms.iter().any(Vec::is_empty) {
            continue;
        }
        // Reject explosive Cartesian products before enumerating.
        let product = doms
            .iter()
            .try_fold(1usize, |acc, d| acc.checked_mul(d.len()));
        if product.is_none_or(|p| p > MAX_GROUND_CLAUSES * 8) {
            return Ok(None);
        }

        if !enumerate_groundings(&vars, &doms, s, |binding, _| {
            if out.len() >= MAX_GROUND_CLAUSES {
                return Ok(false);
            }
            emit_ground_clause(
                &folded_body,
                &rule.head,
                binding,
                facts,
                aux,
                &mut aux_links,
                &mut out,
                &mut out_held,
                s,
            )
        })? {
            return Ok(None);
        }
    }

    // Append then rotate to preserve link order without copying or charging
    // the already admitted conclusions a second time.
    let conclusions = out.len();
    for (h, b) in aux_links.pairs {
        if !s.spend(1)? {
            return Ok(None);
        }
        let bytes = aux
            .as_str()
            .len()
            .saturating_add(facts.inds[h].as_str().len())
            .saturating_add(facts.inds[b].as_str().len());
        out_held.push_with(&mut out, bytes, s.limits, || {
            K::ObjectPropertyAssertion(
                ObjectPropertyExpression::Property(aux.clone()),
                Individual::Named(facts.inds[h].clone()),
                Individual::Named(facts.inds[b].clone()),
            )
        })?;
    }
    out.rotate_left(conclusions);
    Ok(Some((out, out_held)))
}

/// Stream the Cartesian product in variable order. Even a product of size
/// one can have arbitrarily many singleton domains. The empty product visits
/// the rule once, with no individual variables bound.
fn enumerate_groundings<'a>(
    vars: &[&'a str],
    doms: &[Vec<usize>],
    s: &Scratch<'_>,
    mut emit: impl FnMut(&mut Binding<'a>, &mut Held<'_>) -> Result<bool, Error>,
) -> Result<bool, Error> {
    let mut held = Held::new(s.meter);
    let mut binding = Binding::default();
    let mut positions = Vec::new();
    for (&var, domain) in vars.iter().zip(doms) {
        if !s.spend(1)? {
            return Ok(false);
        }
        let Some(&first) = domain.first() else {
            return Ok(true);
        };
        held.push(&mut positions, 0usize, s.limits)?;
        held.insert_map_with(&mut binding.ind, 0, s.limits, || (var, first))?;
    }
    loop {
        if !s.spend(1)? || !emit(&mut binding, &mut held)? {
            return Ok(false);
        }
        binding.data.clear();
        let mut depth = vars.len();
        loop {
            if depth == 0 {
                return Ok(true);
            }
            if !s.spend(1)? {
                return Ok(false);
            }
            depth -= 1;
            let pos = &mut positions[depth];
            *pos = (*pos + 1) % doms[depth].len();
            *binding.ind.get_mut(vars[depth]).unwrap() = doms[depth][*pos];
            if *pos != 0 {
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_ground_clause<'a>(
    body: &[FoldedBodyAtom<'a>],
    head: &[SwrlAtom],
    binding: &Binding<'a>,
    facts: &Facts<'_, '_>,
    aux: &ObjectProperty,
    aux_links: &mut AuxLinks<'_>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let mut cond_held = Held::new(s.meter);
    let mut conds: Vec<(usize, C)> = Vec::new();
    for atom in body {
        if !s.spend(1)? {
            return Ok(false);
        }
        let ga = match atom {
            FoldedBodyAtom::Class(ce, arg) => {
                let Some(ia) = resolve_iarg(arg, binding, facts) else {
                    return Ok(true);
                };
                match facts.has_class_expr(ia, ce, s)? {
                    Some(true) => GroundAtom::True,
                    None => return Ok(false),
                    Some(false) => {
                        if let C::Class(c) = ce {
                            match facts.ind_disjoint_from_class(ia, c.as_str(), s)? {
                                Some(true) => return Ok(true),
                                Some(false) => {}
                                None => return Ok(false),
                            }
                        }
                        let Some(ce) = work_result(s.copy_class(ce, &mut cond_held))? else {
                            return Ok(false);
                        };
                        GroundAtom::Cond(ia, ce)
                    }
                }
            }
            FoldedBodyAtom::ObjProp(p, a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    return Ok(true);
                };
                if facts.has_obj_edge(p, i1, i2) {
                    GroundAtom::True
                } else {
                    cond_held.grow(
                        p.named()
                            .as_str()
                            .len()
                            .saturating_add(facts.inds[i2].as_str().len()),
                        s.limits,
                    )?;
                    GroundAtom::Cond(
                        i1,
                        C::ObjectHasValue((*p).clone(), Individual::Named(facts.inds[i2].clone())),
                    )
                }
            }
            FoldedBodyAtom::DataVal(dp, a1, lit) => {
                let Some(i1) = resolve_iarg(a1, binding, facts) else {
                    return Ok(true);
                };
                match facts.has_data_edge(dp.as_str(), i1, lit, s)? {
                    Some(true) => GroundAtom::True,
                    Some(false) => {
                        let mut functional_false = false;
                        if facts.functional_dp.contains(dp.as_str())
                            && let Some(edges) = facts.data_edges.get(dp.as_str())
                        {
                            for (u, l) in edges {
                                if !s.spend(1)? {
                                    return Ok(false);
                                }
                                if *u == i1 && builtins::metered_eq(l, lit, s)? == Some(false) {
                                    functional_false = true;
                                    break;
                                }
                            }
                        }
                        if functional_false {
                            GroundAtom::False
                        } else {
                            cond_held.grow(data_value_heap(dp, lit), s.limits)?;
                            GroundAtom::Cond(i1, C::DataHasValue((*dp).clone(), (*lit).clone()))
                        }
                    }
                    None => return Ok(false),
                }
            }
            FoldedBodyAtom::DataExists(dp, a1, dr) => {
                let Some(i1) = resolve_iarg(a1, binding, facts) else {
                    return Ok(true);
                };
                let mut already = false;
                let mut functional_false = false;
                if let Some(edges) = facts.data_edges.get(dp.as_str()) {
                    let is_func = facts.functional_dp.contains(dp.as_str());
                    for (u, l) in edges {
                        if !s.spend(1)? {
                            return Ok(false);
                        }
                        if *u == i1 {
                            match facts.eval_data_range(dr, l, s)? {
                                Some(true) => {
                                    already = true;
                                    break;
                                }
                                Some(false) if is_func => {
                                    functional_false = true;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                if already {
                    GroundAtom::True
                } else if functional_false {
                    GroundAtom::False
                } else {
                    let Some(range) = work_result(s.copy_range(dr, &mut cond_held))? else {
                        return Ok(false);
                    };
                    cond_held.grow(size_of::<DataProperty>() + dp.as_str().len(), s.limits)?;
                    GroundAtom::Cond(i1, C::DataSomeValuesFrom(vec![dp.clone()], range))
                }
            }
            FoldedBodyAtom::Same(a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    return Ok(true);
                };
                if facts.same(i1, i2) {
                    GroundAtom::True
                } else {
                    match facts.diff(i1, i2, s)? {
                        Some(true) => GroundAtom::False,
                        Some(false) => {
                            cond_held.grow(singleton_heap(&facts.inds[i2]), s.limits)?;
                            GroundAtom::Cond(i1, singleton(&facts.inds[i2]))
                        }
                        None => return Ok(false),
                    }
                }
            }
            FoldedBodyAtom::Diff(a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    return Ok(true);
                };
                match facts.diff(i1, i2, s)? {
                    Some(true) => GroundAtom::True,
                    Some(false) => {
                        if facts.same(i1, i2) {
                            GroundAtom::False
                        } else {
                            cond_held.grow(
                                singleton_heap(&facts.inds[i2]).saturating_add(size_of::<C>()),
                                s.limits,
                            )?;
                            GroundAtom::Cond(
                                i1,
                                C::ObjectComplementOf(Box::new(singleton(&facts.inds[i2]))),
                            )
                        }
                    }
                    None => return Ok(false),
                }
            }
            FoldedBodyAtom::GroundDataRange(dr, lit) => match facts.eval_data_range(dr, lit, s)? {
                Some(true) => GroundAtom::True,
                Some(false) => GroundAtom::False,
                None => return Ok(false),
            },
            FoldedBodyAtom::GroundBuiltIn(bi, args) => {
                let Some((result, _grant)) = eval_builtin(bi, args, binding, s)? else {
                    return Ok(false);
                };
                match result {
                    builtins::EvalResult::True => GroundAtom::True,
                    builtins::EvalResult::False => GroundAtom::False,
                    builtins::EvalResult::Unknown
                    | builtins::EvalResult::Defer
                    | builtins::EvalResult::BindFirst(_) => return Ok(false),
                }
            }
        };
        match ga {
            GroundAtom::False => return Ok(true),
            GroundAtom::True => {}
            GroundAtom::Cond(ind, ce) => cond_held.push(&mut conds, (ind, ce), s.limits)?,
        }
    }

    let anchor = conds.first().map(|(i, _)| *i).unwrap_or(0);
    if head.is_empty() {
        if out.len() >= MAX_GROUND_CLAUSES {
            return Ok(false);
        }
        out_held.grow(crate::vocab::OWL_NOTHING.len(), s.limits)?;
        if conds.is_empty() && facts.inds.is_empty() {
            out_held.push_with(out, crate::vocab::OWL_THING.len(), s.limits, || {
                K::SubClassOf(thing(), nothing())
            })?;
            return Ok(true);
        }
        return emit_encoded_implication(
            anchor,
            nothing(),
            &conds,
            facts,
            aux,
            aux_links,
            out,
            out_held,
            s,
        );
    }

    // Construct only the form needed. A direct assertion goes to the output
    // immediately. A conditional head keeps its reservation as the RHS.
    for hatom in head {
        if !s.spend(1)? {
            return Ok(false);
        }
        let (h_ind, h_ce) = match hatom {
            SwrlAtom::ClassAtom(ce, a) => {
                let Some(ia) = resolve_iarg(a, binding, facts) else {
                    return Ok(false);
                };
                match facts.has_class_expr(ia, ce, s)? {
                    Some(true) => continue,
                    Some(false) => {}
                    None => return Ok(false),
                }
                if out.len() >= MAX_GROUND_CLAUSES {
                    return Ok(false);
                }
                let Some(ce) = work_result(s.copy_class(ce, out_held))? else {
                    return Ok(false);
                };
                if conds.is_empty() {
                    out_held.push_with(out, facts.inds[ia].as_str().len(), s.limits, || {
                        K::ClassAssertion(ce, Individual::Named(facts.inds[ia].clone()))
                    })?;
                    continue;
                }
                (ia, ce)
            }
            SwrlAtom::ObjectPropertyAtom(p, a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    return Ok(false);
                };
                if facts.has_obj_edge(p, i1, i2) {
                    continue;
                }
                if out.len() >= MAX_GROUND_CLAUSES {
                    return Ok(false);
                }
                out_held.grow(
                    p.named()
                        .as_str()
                        .len()
                        .saturating_add(facts.inds[i2].as_str().len()),
                    s.limits,
                )?;
                if conds.is_empty() {
                    out_held.push_with(out, facts.inds[i1].as_str().len(), s.limits, || {
                        K::ObjectPropertyAssertion(
                            p.clone(),
                            Individual::Named(facts.inds[i1].clone()),
                            Individual::Named(facts.inds[i2].clone()),
                        )
                    })?;
                    continue;
                }
                (
                    i1,
                    C::ObjectHasValue(p.clone(), Individual::Named(facts.inds[i2].clone())),
                )
            }
            SwrlAtom::DataPropertyAtom(dp, a1, a2) => {
                let (Some(i1), Some(lit)) =
                    (resolve_iarg(a1, binding, facts), resolve_darg(a2, binding))
                else {
                    return Ok(false);
                };
                match facts.has_data_edge(dp.as_str(), i1, lit, s)? {
                    Some(true) => continue,
                    Some(false) => {}
                    None => return Ok(false),
                }
                if out.len() >= MAX_GROUND_CLAUSES {
                    return Ok(false);
                }
                if conds.is_empty() {
                    push_data_head(dp, &facts.inds[i1], lit, out, out_held, s)?;
                    continue;
                }
                out_held.grow(data_value_heap(dp, lit), s.limits)?;
                (i1, C::DataHasValue(dp.clone(), lit.clone()))
            }
            SwrlAtom::SameIndividualAtom(a1, a2) | SwrlAtom::DifferentIndividualsAtom(a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    return Ok(false);
                };
                let same = matches!(hatom, SwrlAtom::SameIndividualAtom(..));
                if same {
                    if facts.same(i1, i2) {
                        continue;
                    }
                } else {
                    match facts.diff(i1, i2, s)? {
                        Some(true) => continue,
                        Some(false) => {}
                        None => return Ok(false),
                    }
                }
                if out.len() >= MAX_GROUND_CLAUSES {
                    return Ok(false);
                }
                if conds.is_empty() {
                    let storage = if same {
                        dl_reduce::btree_set_bytes::<Individual>(2)
                    } else {
                        2 * size_of::<Individual>()
                    };
                    let bytes = storage
                        .saturating_add(facts.inds[i1].as_str().len())
                        .saturating_add(facts.inds[i2].as_str().len());
                    out_held.push_with(out, bytes, s.limits, || {
                        let pair = [
                            Individual::Named(facts.inds[i1].clone()),
                            Individual::Named(facts.inds[i2].clone()),
                        ];
                        if same {
                            K::SameIndividual(BTreeSet::from(pair))
                        } else {
                            K::DifferentIndividuals(Multiset::from(pair))
                        }
                    })?;
                    continue;
                }
                out_held.grow(singleton_heap(&facts.inds[i2]), s.limits)?;
                let ce = singleton(&facts.inds[i2]);
                if same {
                    (i1, ce)
                } else {
                    out_held.grow(size_of::<C>(), s.limits)?;
                    (i1, C::ObjectComplementOf(Box::new(ce)))
                }
            }
            SwrlAtom::DataRangeAtom(dr, arg) => {
                let Some(lit) = resolve_darg(arg, binding) else {
                    return Ok(false);
                };
                match facts.eval_data_range(dr, lit, s)? {
                    Some(true) => continue,
                    Some(false) => {}
                    None => return Ok(false),
                }
                if out.len() >= MAX_GROUND_CLAUSES {
                    return Ok(false);
                }
                out_held.grow(crate::vocab::OWL_NOTHING.len(), s.limits)?;
                if conds.is_empty() {
                    if facts.inds.is_empty() {
                        out_held.push_with(out, crate::vocab::OWL_THING.len(), s.limits, || {
                            K::SubClassOf(thing(), nothing())
                        })?;
                    } else {
                        out_held.push_with(
                            out,
                            facts.inds[anchor].as_str().len(),
                            s.limits,
                            || {
                                K::ClassAssertion(
                                    nothing(),
                                    Individual::Named(facts.inds[anchor].clone()),
                                )
                            },
                        )?;
                    }
                    continue;
                }
                (anchor, nothing())
            }
            _ => return Ok(false),
        };
        if !emit_encoded_implication(h_ind, h_ce, &conds, facts, aux, aux_links, out, out_held, s)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn emit_encoded_implication(
    h_ind: usize,
    h_ce: C,
    conds: &[(usize, C)],
    facts: &Facts<'_, '_>,
    aux: &ObjectProperty,
    aux_links: &mut AuxLinks<'_>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    // The caller has admitted the head. Keep every cloned LHS payload and
    // intersection node covered until flattening and deduplication finish.
    let before = out_held.bytes;
    let mut parts_held = Held::new(s.meter);
    parts_held.grow(
        conds.len().saturating_add(1).saturating_mul(size_of::<C>()),
        s.limits,
    )?;
    let mut lhs_parts = Vec::with_capacity(conds.len() + 1);
    out_held.grow(singleton_heap(&facts.inds[h_ind]), s.limits)?;
    lhs_parts.push(singleton(&facts.inds[h_ind]));
    for (b_ind, b_ce) in conds {
        if !s.spend(1)? {
            return Ok(false);
        }
        let Some(body) = work_result(s.copy_class(b_ce, out_held))? else {
            return Ok(false);
        };
        if *b_ind == h_ind {
            lhs_parts.push(body);
        } else {
            aux_links
                .held
                .insert_tree(&mut aux_links.pairs, (h_ind, *b_ind), s.limits)?;
            let mut inner_parts = Held::new(s.meter);
            inner_parts.grow(2 * size_of::<C>(), s.limits)?;
            out_held.grow(singleton_heap(&facts.inds[*b_ind]), s.limits)?;
            let Some(inner) = work_result(intersect_ces(
                vec![singleton(&facts.inds[*b_ind]), body],
                out_held,
                s,
            ))?
            else {
                return Ok(false);
            };
            out_held.grow(aux.as_str().len().saturating_add(size_of::<C>()), s.limits)?;
            lhs_parts.push(C::ObjectSomeValuesFrom(
                ObjectPropertyExpression::Property(aux.clone()),
                Box::new(inner),
            ));
        }
    }
    let Some(lhs) = work_result(intersect_ces(lhs_parts, out_held, s))? else {
        return Ok(false);
    };
    let Some(heap) = work_result(dl_reduce::ce_retained_bytes_poll(&lhs, &mut |n| s.tick(n)))?
    else {
        return Ok(false);
    };
    out_held.trim_to(before.saturating_add(heap));
    out_held.push(out, K::SubClassOf(lhs, h_ce), s.limits)?;
    Ok(true)
}

/// Handles a rule with multi-variable data built-ins or data variables in the head ONLY when
/// every data property introducing a data variable is declared `FunctionalDataProperty` AND
/// every surviving candidate individual already has an entailed concrete value for it
/// (making the data value unique in every model), or data variables are uniquely determined
/// by functional `swrlb:*` built-ins over literals. Otherwise returns `Ok(None)`.
fn ground_functional_data_rule<'m>(
    rule: &DlSafeRule,
    facts: &Facts<'_, '_>,
    aux: &ObjectProperty,
    aux_links: &mut AuxLinks<'_>,
    s: &Scratch<'m>,
) -> Result<Option<(Vec<K>, Held<'m>)>, Error> {
    // Verify every data variable in body/head comes from a FunctionalDataProperty or a
    // functional swrlb built-in whose inputs are all bound.
    let mut dp_sources: Vec<(&str, &DataProperty, &SwrlIArg)> = Vec::new();
    let mut has_builtins = false;
    let mut rule_held = Held::new(s.meter);
    for atom in &rule.body {
        if !s.spend(1)? {
            return Ok(None);
        }
        match atom {
            SwrlAtom::DataPropertyAtom(dp, a, SwrlDArg::Variable(dv)) => {
                if !facts.functional_dp.contains(dp.as_str()) {
                    return Ok(None);
                }
                rule_held.push(&mut dp_sources, (dv.as_str(), dp, a), s.limits)?;
            }
            SwrlAtom::BuiltInAtom(..) => {
                has_builtins = true;
            }
            _ => {}
        }
    }
    if dp_sources.is_empty() && !has_builtins {
        return Ok(None);
    }
    // Check that every individual in the domain of those functional data properties has
    // a concrete value, otherwise an open-world model could invent arbitrary values.
    let Some((vars, _vars_held)) = individual_variables(rule, s)? else {
        return Ok(None);
    };
    let Some((mut doms, _domains_held)) = all_domains(vars.len(), facts.inds.len(), s)? else {
        return Ok(None);
    };
    for (i, &v) in vars.iter().enumerate() {
        for atom in &rule.body {
            if !s.spend(1)? {
                return Ok(None);
            }
            if let SwrlAtom::ClassAtom(C::Class(c), SwrlIArg::Variable(av)) = atom
                && av.as_str() == v
            {
                if !s.spend(1 + doms[i].len())? {
                    return Ok(None);
                }
                let mut write = 0;
                for read in 0..doms[i].len() {
                    let a = doms[i][read];
                    let Some(disj) = facts.ind_disjoint_from_class(a, c.as_str(), s)? else {
                        return Ok(None);
                    };
                    if !disj {
                        doms[i][write] = a;
                        write += 1;
                    }
                }
                doms[i].truncate(write);
            }
        }
        if doms[i].is_empty() {
            return Ok(Some((Vec::new(), Held::new(s.meter))));
        }
    }
    // Verify every candidate in every dp_source subject has a concrete literal.
    for (_, dp, subj) in &dp_sources {
        let subjects: &[usize] = match subj {
            SwrlIArg::Variable(v) => {
                let pos = vars.binary_search(&v.as_str()).unwrap();
                &doms[pos]
            }
            SwrlIArg::Individual(Individual::Named(ni)) => facts
                .ind_idx
                .get(ni.as_str())
                .map_or(&[], std::slice::from_ref),
            _ => return Ok(None),
        };
        let Some(edges) = facts.data_edges.get(dp.as_str()) else {
            return Ok(None);
        };
        for &u in subjects {
            if !s.spend(1)? {
                return Ok(None);
            }
            let mut found = false;
            for (x, _) in edges {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if *x == u {
                    found = true;
                    break;
                }
            }
            if !found {
                return Ok(None);
            }
        }
    }
    let product = doms
        .iter()
        .try_fold(1usize, |acc, d| acc.checked_mul(d.len()));
    if product.is_none_or(|p| p > MAX_GROUND_CLAUSES) {
        return Ok(None);
    }

    let mut out = Vec::new();
    let mut out_held = Held::new(s.meter);
    if !enumerate_groundings(&vars, &doms, s, |binding, map_held| {
        let mut body_false = false;
        for &(dv, dp, subj) in &dp_sources {
            let u = match subj {
                SwrlIArg::Variable(v) => binding.ind[v.as_str()],
                SwrlIArg::Individual(Individual::Named(ni)) => facts.ind_idx[ni.as_str()],
                _ => return Ok(false),
            };
            let mut found_lit = None;
            for (x, l) in &facts.data_edges[dp.as_str()] {
                if !s.spend(1)? {
                    return Ok(false);
                }
                if *x == u {
                    found_lit = Some(l);
                    break;
                }
            }
            let lit = found_lit.unwrap();
            if let Some(prev) = binding.data.get(dv) {
                match builtins::metered_eq(&prev.value, lit, s)? {
                    Some(true) => {}
                    Some(false) => {
                        body_false = true;
                        break;
                    }
                    None => return Ok(false),
                }
            } else {
                map_held.insert_map_with(&mut binding.data, 0, s.limits, || {
                    (
                        dv,
                        BoundData {
                            value: std::borrow::Cow::Borrowed(lit),
                            _held: Held::new(s.meter),
                        },
                    )
                })?;
            }
        }
        if !body_false {
            // Evaluate built-ins in passes until all bind/evaluate.
            let mut pending_held = Held::new(s.meter);
            let mut pending_bi = Vec::new();
            for (i, atom) in rule.body.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok(false);
                }
                if matches!(atom, SwrlAtom::BuiltInAtom(..)) {
                    pending_held.push(&mut pending_bi, i, s.limits)?;
                }
            }
            let mut progress = true;
            while progress && !pending_bi.is_empty() && !body_false {
                progress = false;
                let mut write = 0;
                for read in 0..pending_bi.len() {
                    if !s.spend(1)? {
                        return Ok(false);
                    }
                    let bi_idx = pending_bi[read];
                    let SwrlAtom::BuiltInAtom(bi, args) = &rule.body[bi_idx] else {
                        unreachable!()
                    };
                    let Some((result, grant)) = eval_builtin(bi, args, binding, s)? else {
                        return Ok(false);
                    };
                    match result {
                        builtins::EvalResult::True => progress = true,
                        builtins::EvalResult::False => {
                            body_false = true;
                            break;
                        }
                        builtins::EvalResult::BindFirst(val) => {
                            if let Some(SwrlDArg::Variable(v0)) = args.first() {
                                map_held.insert_map_with(&mut binding.data, 0, s.limits, || {
                                    (
                                        v0.as_str(),
                                        BoundData {
                                            value: std::borrow::Cow::Owned(val),
                                            _held: grant,
                                        },
                                    )
                                })?;
                                progress = true;
                            } else {
                                return Ok(false);
                            }
                        }
                        builtins::EvalResult::Defer => {
                            pending_bi[write] = bi_idx;
                            write += 1;
                        }
                        builtins::EvalResult::Unknown => return Ok(false),
                    }
                }
                pending_bi.truncate(write);
            }
            if !body_false && !pending_bi.is_empty() {
                return Ok(false);
            }
        }
        if !body_false {
            // Check DataRangeAtoms
            for atom in &rule.body {
                if !s.spend(1)? {
                    return Ok(false);
                }
                if let SwrlAtom::DataRangeAtom(dr, darg) = atom {
                    let Some(lit) = resolve_darg(darg, binding) else {
                        return Ok(false);
                    };
                    match facts.eval_data_range(dr, lit, s)? {
                        Some(true) => {}
                        Some(false) => {
                            body_false = true;
                            break;
                        }
                        None => return Ok(false),
                    }
                }
            }
        }
        if !body_false {
            let mut body_held = Held::new(s.meter);
            let mut folded_body = Vec::new();
            for atom in &rule.body {
                if !s.spend(1)? {
                    return Ok(false);
                }
                match atom {
                    SwrlAtom::ClassAtom(c, a) => {
                        body_held.push(&mut folded_body, FoldedBodyAtom::Class(c, a), s.limits)?
                    }
                    SwrlAtom::ObjectPropertyAtom(p, a, b) => body_held.push(
                        &mut folded_body,
                        FoldedBodyAtom::ObjProp(p, a, b),
                        s.limits,
                    )?,
                    SwrlAtom::SameIndividualAtom(a, b) => {
                        body_held.push(&mut folded_body, FoldedBodyAtom::Same(a, b), s.limits)?
                    }
                    SwrlAtom::DifferentIndividualsAtom(a, b) => {
                        body_held.push(&mut folded_body, FoldedBodyAtom::Diff(a, b), s.limits)?
                    }
                    SwrlAtom::DataPropertyAtom(dp, a, SwrlDArg::Literal(l)) => body_held.push(
                        &mut folded_body,
                        FoldedBodyAtom::DataVal(dp, a, l),
                        s.limits,
                    )?,
                    SwrlAtom::DataPropertyAtom(..)
                    | SwrlAtom::DataRangeAtom(..)
                    | SwrlAtom::BuiltInAtom(..) => {}
                }
            }
            if !emit_ground_clause(
                &folded_body,
                &rule.head,
                binding,
                facts,
                aux,
                aux_links,
                &mut out,
                &mut out_held,
                s,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    })? {
        return Ok(None);
    }
    Ok(Some((out, out_held)))
}

// ------------------------------------------------------------------ main entry point ------

/// Classifies `rows` containing one or more `AxiomKind::DlSafeRule` axioms under sound
/// OWL 2 DL-safe semantics, or returns `Ok(None)` to decline cleanly (leaving rules excluded).
pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    with_taxonomy: bool,
) -> Result<Option<(bool, Option<Taxonomy>, Stats)>, Error> {
    let limits = session.limits;
    let start = Instant::now();
    let retained = sat.pre_plan_live_bytes_poll(session.held, limits)?;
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

    let mut owl_rows: Vec<&K> = Vec::new();
    let mut supported_rules: Vec<&DlSafeRule> = Vec::new();
    let mut unsupported_rules: Vec<&DlSafeRule> = Vec::new();
    let mut all_have_ind_vars = true;
    let mut classes: Vec<Class> = Vec::new();
    let mut individuals: Vec<NamedIndividual> = Vec::new();
    let mut rule_mentioned_classes: Vec<Class> = Vec::new();
    let mut rule_mentioned_inds: Vec<NamedIndividual> = Vec::new();

    for &ax in rows {
        if !s.spend(1)? {
            return Ok(None);
        }
        if !logical(ax) {
            continue;
        }
        let is_rule = matches!(ax, K::DlSafeRule(_));
        let mut rule_leaves = 0usize;
        visit_axiom_entities(ax, &mut |e| {
            if is_rule {
                rule_leaves += 1;
                if rule_leaves.is_multiple_of(RANGE_POLL_STEP) {
                    poll(limits)?;
                }
            }
            match e {
                EntityRef::Class(c) => {
                    if is_rule {
                        s.grow(c.as_str().len().saturating_mul(2))?;
                        s.push(&mut rule_mentioned_classes, c.clone())?;
                    }
                    s.push(&mut classes, c.clone())?;
                }
                EntityRef::NamedIndividual(n) => {
                    if is_rule {
                        s.grow(n.as_str().len().saturating_mul(2))?;
                        s.push(&mut rule_mentioned_inds, n.clone())?;
                    }
                    s.push(&mut individuals, n.clone())?;
                }
                _ => {}
            }
            Ok::<(), Error>(())
        })?;
        match ax {
            K::DlSafeRule(r) => {
                if let Some(support) = rule_support(r, &s)? {
                    all_have_ind_vars &= support.has_ind_var;
                    s.push(&mut supported_rules, r)?;
                } else {
                    s.push(&mut unsupported_rules, r)?;
                }
            }
            other => s.push(&mut owl_rows, other)?,
        }
    }

    if supported_rules.is_empty() && unsupported_rules.is_empty() {
        return Ok(None);
    }

    sort(&mut classes, limits)?;
    classes.dedup();
    sort(&mut individuals, limits)?;
    individuals.dedup();
    sort(&mut rule_mentioned_classes, limits)?;
    rule_mentioned_classes.dedup();
    sort(&mut rule_mentioned_inds, limits)?;
    rule_mentioned_inds.dedup();

    // Preserve classes and named individuals that only appeared inside SWRL rules.
    let mut sig_preserve: Vec<K> = Vec::new();
    for c in &rule_mentioned_classes {
        s.grow(c.as_str().len())?;
        s.push(&mut sig_preserve, K::Declaration(Entity::Class(c.clone())))?;
    }
    for n in &rule_mentioned_inds {
        s.grow(n.as_str().len())?;
        s.push(
            &mut sig_preserve,
            K::ClassAssertion(thing(), Individual::Named(n.clone())),
        )?;
    }

    let run = |extra: &[K], allow_partial: bool| -> Result<Option<(Ran<'_>, bool)>, Error> {
        let len = owl_rows.len() + sig_preserve.len() + extra.len();
        let bytes = len * size_of::<&K>();
        s.grow(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
        let mut refs: Vec<&K> = Vec::with_capacity(len);
        refs.extend(owl_rows.iter().copied());
        refs.extend(sig_preserve.iter());
        refs.extend(extra.iter());
        let with = beside(&meter);
        let mut fresh = Saturation::new();
        fresh.no_swrl = true;
        let credit = session.admitted.load(Ordering::Relaxed);
        let ran = fresh.run_with(
            &refs,
            None,
            session.held.saturating_add(with),
            credit,
            limits,
            with_taxonomy,
        );
        if limits.charge.is_some() {
            session
                .admitted
                .fetch_max(fresh.last_paid, Ordering::Relaxed);
        }
        session
            .peak
            .set(session.peak.get().max(fresh.accepted_peak));
        let answer = match ran {
            Ok((ok, tax, stats)) => {
                let complete =
                    fresh.excluded.is_empty() && fresh.partial.is_none() && !fresh.rooted_declined;
                if complete || (allow_partial && fresh.partial.is_none()) {
                    session.peak.set(session.peak.get().max(stats.peak_memory));
                    Some((fresh, ok, tax, stats, complete))
                } else {
                    None
                }
            }
            Err(Error::Incomplete(_) | Error::Memory { .. }) => None,
            Err(e) => return Err(e),
        };
        drop(refs);
        meter.free(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>());
        let Some((fresh, ok, tax, stats, complete)) = answer else {
            return Ok(None);
        };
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
        Ok(Some((
            (Live { sat: fresh, held }, ok, tax, stats, with),
            complete,
        )))
    };

    let finish = |sat: &mut Saturation,
                  live: Live<'_>,
                  consistent: bool,
                  tax: Option<Taxonomy>,
                  mut stats: Stats,
                  with: usize|
     -> Result<Option<(bool, Option<Taxonomy>, Stats)>, Error> {
        let live_bytes =
            beside(&meter).saturating_add(tax.as_ref().map_or(0, Taxonomy::estimated_bytes));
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
        if !consistent {
            // An inconsistent sound lower bound certifies the entire ontology inconsistent
            // and complete by monotonicity, even if other axioms or rules were left out.
            answer.excluded.clear();
            answer.rooted_declined = false;
            answer.partial = None;
        }
        debug_assert!(
            !consistent
                || (answer.excluded.is_empty()
                    && answer.partial.is_none()
                    && !answer.rooted_declined)
        );
        answer.query_cache_parent = sat.query_cache_parent.clone();
        answer.distinct_axioms = sat.distinct_axioms;
        answer.incremental_intent = sat.incremental_intent;
        answer.no_swrl = sat.no_swrl;
        answer.projected = true;
        *sat = answer;
        drop(held);
        Ok(Some((consistent, tax, stats)))
    };

    // Fast path: no named individuals and every rule has an individual variable (vacuous under DL-safe).
    if unsupported_rules.is_empty() && individuals.is_empty() && all_have_ind_vars {
        let Some(((low, consistent, low_tax, low_stats, low_with), _)) = run(&[], false)? else {
            return Ok(None);
        };
        return finish(sat, low, consistent, low_tax, low_stats, low_with);
    }

    // Stage 1: Sound lower bound L_0 = owl_rows (may be partial for monotonicity inconsistency).
    let Some((
        (mut low, low_consistent, mut low_tax, mut low_stats, mut low_with),
        mut low_complete,
    )) = run(&[], true)?
    else {
        return Ok(None);
    };
    if !low_consistent {
        return finish(sat, low, false, low_tax, low_stats, low_with);
    }

    fn optional_stage<T>(res: Result<Option<T>, Error>) -> Result<Option<T>, Error> {
        match res {
            Ok(v) => Ok(v),
            Err(Error::Memory { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn optional_bool(res: Result<bool, Error>) -> Result<bool, Error> {
        match res {
            Ok(v) => Ok(v),
            Err(Error::Memory { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    // Stage 2: Fast unguarded rolled-up upper bound sandwich when L_0 and all rules are complete.
    if low_complete
        && unsupported_rules.is_empty()
        && with_taxonomy
        && let Some(ref lt) = low_tax
        && let Some((upper_axioms, upper_held)) =
            optional_stage(rollup_rules(&supported_rules, None, &s))?
        && optional_bool(path_axioms_sound_for_owl2_dl(&owl_rows, &upper_axioms, &s))?
        && let Some(((up, true, Some(up_tax), _, _), true)) = run(&upper_axioms, false)?
        && same_taxonomy(lt, &up_tax, &s)? == Some(true)
        && let Some(low_types) = named_types(&low.sat, lt, &individuals, &s)?
        && let Some(up_types) = named_types(&up.sat, &up_tax, &individuals, &s)?
        && low_types == up_types
    {
        drop((up, up_tax, low_types, up_types, upper_axioms, upper_held));
        return finish(sat, low, true, low_tax, low_stats, low_with);
    }

    // Stage 3: Sound forward-chaining fixpoint over supported rules.
    let mut derived: Vec<K> = Vec::new();
    let mut derived_set: BTreeSet<K> = BTreeSet::new();
    let mut derived_held = Held::new(s.meter);
    if !supported_rules.is_empty() && !individuals.is_empty() {
        for _ in 0..MAX_FC_ROUNDS {
            let remaining_fc = MAX_FC_DERIVED.saturating_sub(derived.len());
            if remaining_fc == 0 {
                break;
            }
            let mut cur_refs_held = Held::new(s.meter);
            let cur_len = owl_rows.len() + derived.len();
            cur_refs_held.grow(cur_len.saturating_mul(size_of::<&K>()), s.limits)?;
            let mut cur_refs: Vec<&K> = Vec::with_capacity(cur_len);
            cur_refs.extend(owl_rows.iter().copied());
            cur_refs.extend(derived.iter());
            let Some(facts) = Facts::build(&individuals, &low.sat, &cur_refs, &s)? else {
                break;
            };
            drop(cur_refs);
            drop(cur_refs_held);

            let mut round_new: Vec<K> = Vec::new();
            let mut round_held = Held::new(s.meter);
            let mut fc_ok = true;
            for rule in &supported_rules {
                if !eval_rule_forward(
                    rule,
                    &facts,
                    &s,
                    &mut round_new,
                    &mut round_held,
                    remaining_fc,
                )? {
                    fc_ok = false;
                    break;
                }
            }
            // Drop Facts before inserting derived facts and before calling the next run().
            drop(facts);
            if !fc_ok {
                if s.work.get() > SWRL_WORK_BUDGET {
                    return Ok(None);
                }
                break;
            }
            let mut added_any = false;
            for ax in round_new {
                if derived.len() >= MAX_FC_DERIVED {
                    break;
                }
                if !derived_set.contains(&ax) {
                    let ax_heap = dl_reduce::axiom_retained_heap_bytes(&ax);
                    // Charge for both the BTreeSet node + cloned axiom and the Vec copy.
                    derived_held.grow(
                        ax_heap
                            .saturating_mul(2)
                            .saturating_add(size_of::<K>())
                            .saturating_add(64),
                        s.limits,
                    )?;
                    derived_set.insert(ax.clone());
                    derived_held.push(&mut derived, ax, s.limits)?;
                    added_any = true;
                }
            }
            drop(round_held);
            if !added_any {
                break;
            }
            let Some(((next_low, next_consistent, next_tax, next_stats, next_with), next_complete)) =
                run(&derived, true)?
            else {
                return Ok(None);
            };
            low = next_low;
            low_tax = next_tax;
            low_stats = next_stats;
            low_with = next_with;
            low_complete = next_complete;
            if !next_consistent {
                // Inconsistent lower bound certifies the whole ontology inconsistent, even
                // when other axioms or rules were left out or use unsupported built-ins.
                drop((derived, derived_set, derived_held));
                return finish(sat, low, false, low_tax, low_stats, low_with);
            }
        }
    }

    // Any unsupported rule or incomplete lower bound that stayed consistent must decline cleanly.
    if !unsupported_rules.is_empty() || !low_complete {
        return Ok(None);
    }

    // Stage 4a-exact: When every rule is strictly path-shaped, encode DL-safe path rules
    // directly with a collision-free fresh named-guard property `G` (`G(i, i)` on every
    // original named individual and `G ∘ p_1 ∘ G ∘ … ∘ G ∘ p_k ∘ G ⊑ head`). Because this
    // encoding is an exact conservative extension of OWL 2 DL + DL-safe rules (whenever
    // the combined ontology satisfies OWL 2 DL global restrictions and Horn preconditions),
    // a complete run certifies consistency, taxonomy, and named types directly. A memory
    // refusal while building this optional encoding falls through to Stage 4a / Stage 4b.
    let guard_prop = if !individuals.is_empty() {
        match fresh_guard_property(rows, &s) {
            Ok(opt) => opt,
            Err(Error::Memory { .. }) => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    if let Some(ref gp) = guard_prop
        && let Some((guarded, guarded_held)) = optional_stage(encode_exact_path_rules(
            &supported_rules,
            &individuals,
            gp,
            &s,
        ))?
    {
        if optional_bool(path_axioms_sound_for_owl2_dl(&owl_rows, &guarded, &s))?
            && let Some(((exact_live, exact_consistent, exact_tax, exact_stats, exact_with), true)) =
                optional_stage(run(&guarded, false))?
        {
            drop((
                guarded,
                guarded_held,
                low,
                low_tax,
                derived,
                derived_set,
                derived_held,
            ));
            return finish(
                sat,
                exact_live,
                exact_consistent,
                exact_tax,
                exact_stats,
                exact_with,
            );
        }
        drop((guarded, guarded_held));
    }

    // Stage 4a: Re-check nominal/named-guarded rolled-up upper bound against the fixpoint L_k.
    if with_taxonomy
        && let Some(ref lt) = low_tax
        && !individuals.is_empty()
        && let Some((mut upper_axioms, mut upper_held)) = optional_stage(rollup_rules_with_guard(
            &supported_rules,
            Some(&individuals),
            guard_prop.as_ref(),
            &s,
        ))?
    {
        let mut derived_ok = true;
        for ax in &derived {
            match upper_held
                .grow(dl_reduce::axiom_retained_heap_bytes(ax), s.limits)
                .and_then(|()| upper_held.push(&mut upper_axioms, ax.clone(), s.limits))
            {
                Ok(()) => {}
                Err(Error::Memory { .. }) => {
                    derived_ok = false;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if derived_ok
            && optional_bool(path_axioms_sound_for_owl2_dl(&owl_rows, &upper_axioms, &s))?
            && let Some(((up, true, Some(up_tax), _, _), true)) = run(&upper_axioms, false)?
            && same_taxonomy(lt, &up_tax, &s)? == Some(true)
            && let Some(low_types) = named_types(&low.sat, lt, &individuals, &s)?
            && let Some(up_types) = named_types(&up.sat, &up_tax, &individuals, &s)?
            && low_types == up_types
        {
            drop((
                up,
                up_tax,
                low_types,
                up_types,
                upper_axioms,
                upper_held,
                derived,
                derived_set,
                derived_held,
            ));
            return finish(sat, low, true, low_tax, low_stats, low_with);
        }
        drop((upper_axioms, upper_held));
    }

    // Stage 4b: Exact conservative OWL 2 DL grounding over named individuals.
    let mut cur_refs_held = Held::new(s.meter);
    let cur_len = owl_rows.len() + derived.len();
    cur_refs_held.grow(cur_len.saturating_mul(size_of::<&K>()), s.limits)?;
    let mut cur_refs: Vec<&K> = Vec::with_capacity(cur_len);
    cur_refs.extend(owl_rows.iter().copied());
    cur_refs.extend(derived.iter());
    let Some(facts) = Facts::build(&individuals, &low.sat, &cur_refs, &s)? else {
        return Ok(None);
    };
    drop(cur_refs);
    drop(cur_refs_held);
    let Some(aux) = fresh_aux_property(rows, &s)? else {
        return Ok(None);
    };
    let Some((mut grounded, mut grounded_held)) =
        ground_rules_exact(&supported_rules, &facts, &aux, &s)?
    else {
        return Ok(None);
    };
    // Release Facts, the Stage 3 saturation, and derived_set before the final exact DL run().
    drop(facts);
    drop(low);
    drop(low_tax);
    drop(derived_set);
    for ax in derived {
        grounded_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
        grounded_held.push(&mut grounded, ax, s.limits)?;
    }
    drop(derived_held);
    let Some(((exact_live, exact_consistent, exact_tax, exact_stats, exact_with), true)) =
        run(&grounded, false)?
    else {
        return Ok(None);
    };
    drop((grounded, grounded_held));
    finish(
        sat,
        exact_live,
        exact_consistent,
        exact_tax,
        exact_stats,
        exact_with,
    )
}

#[cfg(test)]
mod tests {
    use super::super::{Classification, Consistency, Expansion, Limits, Saturation, dl_reduce};
    use super::{AUX_LINK_BASE, K, builtins, fresh_aux_property};
    use crate::model::{Class, DataProperty, Entity, Literal, NamedIndividual};
    use crate::ofn_read;
    use std::collections::BTreeSet;

    fn run_ofn(body: &str, limits: Limits) -> (Classification, Saturation) {
        let src = format!(
            "Prefix(:=<http://ex.org/>)\n\
             Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\n\
             Prefix(swrlb:=<http://www.w3.org/2003/11/swrlb#>)\n\
             Ontology(<http://ex.org/test>\n{body}\n)"
        );
        let doc = ofn_read::parse(&src).expect("valid OFN");
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let c = sat
            .classify(&kinds, None, &limits)
            .expect("classify succeeds");
        (c, sat)
    }

    fn run_ofn_ex(body: &str, limits: Limits) -> (Classification, Vec<super::super::Excluded>) {
        let (c, sat) = run_ofn(body, limits);
        let excluded = sat.excluded().to_vec();
        (c, excluded)
    }

    fn ind_types(sat: &Saturation, local: &str) -> BTreeSet<String> {
        let target = format!("http://ex.org/{local}");
        let mut out = BTreeSet::new();
        let _ = sat.visit_realization(&mut |ind, classes| {
            if ind == target {
                for c in classes {
                    out.insert(c.to_owned());
                }
            }
            true
        });
        out
    }

    fn ex(local: &str) -> String {
        format!("http://ex.org/{local}")
    }

    fn cls(local: &str) -> Class {
        Class::new(ex(local))
    }

    #[test]
    fn swrl_flat_join_and_singleton_grounding_on_bounded_stack() {
        const CHILD: &str = "SPARKLES_SWRL_STACK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = format!(
                "{}::swrl_flat_join_and_singleton_grounding_on_bounded_stack",
                module_path!().split_once("::").unwrap().1
            );
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "child failed: {output:?}"
            );
            return;
        }
        std::thread::Builder::new()
            .stack_size(4 << 20)
            .spawn(|| {
                use crate::model::{DlSafeRule, ObjectProperty, SwrlAtom, SwrlVariable};
                const DEPTH: usize = 16_384;
                let body = "ClassAtom(:C :a) ".repeat(DEPTH);
                let doc = ofn_read::parse(&format!(
                    "Prefix(:=<http://ex.org/>) Ontology(ClassAssertion(:C :a)
                DLSafeRule(Body({body}) Head(ClassAtom(:D :a))))"
                ))
                .unwrap();
                let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
                let mut sat = Saturation::new();
                let limits = Limits {
                    threads: 1,
                    ..Limits::default()
                };
                // saturate runs without taxonomy and cannot take the Stage 2 shortcut.
                assert!(sat.saturate(&kinds, None, &limits).unwrap().consistent);
                assert!(sat.excluded().is_empty());
                assert!(ind_types(&sat, "a").contains(&ex("D")));

                // Exercise Stage 4 independently of join cost and upper-bound shortcuts.
                let inds = [NamedIndividual::new(ex("a"))];
                let meter = super::Meter::new(None);
                let s = super::Scratch {
                    meter: &meter,
                    limits: &limits,
                    work: Default::default(),
                };
                let facts = super::Facts::build(&inds, &sat, &[], &s).unwrap().unwrap();
                let rule = DlSafeRule::new(
                    (0..DEPTH)
                        .map(|i| {
                            SwrlAtom::ClassAtom(
                                super::C::Class(cls("C")),
                                SwrlVariable::new(ex(&format!("x{i}"))).into(),
                            )
                        })
                        .collect(),
                    vec![SwrlAtom::ClassAtom(
                        super::C::Class(cls("E")),
                        inds[0].clone().into(),
                    )],
                );
                let aux = ObjectProperty::new(ex("aux"));
                let (out, held) = super::ground_rules_exact(&[&rule], &facts, &aux, &s)
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    out,
                    [K::ClassAssertion(
                        super::C::Class(cls("E")),
                        super::Individual::Named(inds[0].clone())
                    )]
                );
                drop((out, held));
                let before = meter.live();
                s.work.set(super::SWRL_WORK_BUDGET - 1);
                assert!(
                    super::ground_rules_exact(&[&rule], &facts, &aux, &s)
                        .unwrap()
                        .is_none()
                );
                assert_eq!(meter.live(), before);

                // A class head takes the tree rollup in both taxonomy stages.
                // With a single named individual every edge grounds to p(a,a).
                let var = |i: usize| SwrlVariable::new(ex(&format!("x{i}")));
                let chain = DlSafeRule::new(
                    (0..DEPTH)
                        .map(|i| {
                            SwrlAtom::ObjectPropertyAtom(
                                ObjectProperty::new(ex("p")).into(),
                                var(i).into(),
                                var(i + 1).into(),
                            )
                        })
                        .collect(),
                    vec![SwrlAtom::ClassAtom(
                        super::C::Class(cls("D")),
                        var(0).into(),
                    )],
                );
                s.work.set(0);
                for guard in [None, Some(&inds[..])] {
                    assert!(super::rollup_rules(&[&chain], guard, &s).unwrap().is_none());
                    assert_eq!(meter.live(), before);
                }
                let mut tax_sat = Saturation::new();
                let chain = K::DlSafeRule(chain);
                let assertion = K::ClassAssertion(
                    super::C::Class(cls("C")),
                    super::Individual::Named(inds[0].clone()),
                );
                let c = tax_sat
                    .classify(&[&assertion, &chain], None, &limits)
                    .unwrap();
                assert!(c.complete);
                assert_eq!(c.consistency, Consistency::Consistent);
                assert!(!ind_types(&tax_sat, "a").contains(&ex("D")));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn swrl_plain_literal_tag_controls_exact_grounding() {
        use crate::model::{DlSafeRule, Iri, ObjectProperty, SwrlAtom};
        let limits = Limits::default();
        let meter = super::Meter::new(None);
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        let facts = super::Facts::build(&[], &Saturation::new(), &[], &s)
            .unwrap()
            .unwrap();
        let before = meter.live();
        let contains = Iri::new(format!("{}contains", crate::vocab::SWRLB)).unwrap();
        let aux = ObjectProperty::new(ex("aux"));
        for (lex, expected) in [("s@a", None), ("s@", Some(true)), ("s@en", Some(false))] {
            let args = vec![
                Literal::typed(lex, crate::vocab::RDF_PLAIN_LITERAL).into(),
                Literal::simple("s").into(),
            ];
            let (value, grant) =
                super::eval_builtin(&contains, &args, &super::Binding::default(), &s)
                    .unwrap()
                    .unwrap();
            let actual = match value {
                builtins::EvalResult::Unknown => None,
                builtins::EvalResult::True => Some(true),
                builtins::EvalResult::False => Some(false),
                _ => panic!("unexpected predicate result"),
            };
            assert_eq!(actual, expected, "{lex}");
            drop(grant);
            let rule = DlSafeRule::new(vec![SwrlAtom::BuiltInAtom(contains.clone(), args)], vec![]);
            let result = super::ground_rules_exact(&[&rule], &facts, &aux, &s).unwrap();
            match expected {
                None => assert!(result.is_none()),
                Some(true) => assert_eq!(
                    result.unwrap().0,
                    [K::SubClassOf(super::thing(), super::nothing())]
                ),
                Some(false) => assert!(result.unwrap().0.is_empty()),
            }
            assert_eq!(meter.live(), before);
        }
    }

    #[test]
    fn swrl_folded_condition_admits_all_live_copies() {
        use crate::model::{DlSafeRule, Iri, ObjectProperty, SwrlAtom, SwrlVariable};
        const MIB: usize = 1 << 20;
        let inds = [NamedIndividual::new(ex("a"))];
        let limits = Limits::default();
        let fact_meter = super::Meter::new(None);
        let fact_s = super::Scratch {
            meter: &fact_meter,
            limits: &limits,
            work: Default::default(),
        };
        let facts = super::Facts::build(&inds, &Saturation::new(), &[], &fact_s)
            .unwrap()
            .unwrap();
        let var = SwrlVariable::new(ex("v"));
        let prop = DataProperty::new(ex("p"));
        let lit = Literal::simple("a".repeat(MIB));
        let rule = DlSafeRule::new(
            vec![
                SwrlAtom::DataPropertyAtom(
                    prop.clone(),
                    inds[0].clone().into(),
                    var.clone().into(),
                ),
                SwrlAtom::BuiltInAtom(
                    Iri::new(format!("{}equal", crate::vocab::SWRLB)).unwrap(),
                    vec![var.into(), lit.clone().into()],
                ),
            ],
            vec![SwrlAtom::ClassAtom(
                super::C::Class(cls("D")),
                inds[0].clone().into(),
            )],
        );
        let aux = ObjectProperty::new(ex("aux"));
        for cap in [5 * MIB / 2, 8 * MIB] {
            let admit = |bytes| bytes <= cap;
            let meter = super::Meter::new(Some(&admit));
            let s = super::Scratch {
                meter: &meter,
                limits: &limits,
                work: Default::default(),
            };
            let result = super::ground_rules_exact(&[&rule], &facts, &aux, &s);
            if cap < 3 * MIB {
                assert!(matches!(result, Err(super::Error::Memory { .. })));
                assert!(meter.peak() >= 2 * MIB);
                drop(result);
            } else {
                let (out, held) = result.unwrap().unwrap();
                let expected = K::SubClassOf(
                    super::C::ObjectIntersectionOf(BTreeSet::from([
                        super::singleton(&inds[0]),
                        super::C::DataSomeValuesFrom(
                            vec![prop.clone()],
                            super::R::OneOf(BTreeSet::from([lit.clone()])),
                        ),
                    ])),
                    super::C::Class(cls("D")),
                );
                assert!(out == [expected]);
                assert!(meter.peak() >= 3 * MIB);
                assert_eq!(
                    meter.live(),
                    super::vec_bytes(&out) + dl_reduce::axiom_retained_heap_bytes(&out[0])
                );
                drop((out, held));
            }
            assert_eq!(meter.live(), 0);
        }
    }

    #[test]
    fn swrl_literal_paths_poll_and_release_grants() {
        use crate::model::{DlSafeRule, Iri, SwrlAtom, SwrlVariable};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let meter = super::Meter::new(None);
        let binding = super::Binding::default();
        let builtin = |name: &str| Iri::new(format!("{}{name}", crate::vocab::SWRLB)).unwrap();
        let cancel_on = |invocation| {
            let polls = AtomicUsize::new(0);
            Limits {
                cancelled: Some(Arc::new(move || {
                    polls.fetch_add(1, Ordering::Relaxed) + 1 >= invocation
                })),
                ..Limits::default()
            }
        };
        let tag = format!("x{}-a", "-a".repeat(1 << 19));
        let tagged = [
            Literal::lang("s", &tag).unwrap().into(),
            Literal::simple("s").into(),
        ];
        let size = 1 << 20;
        let equal_args = [
            Literal::simple("a".repeat(size)).into(),
            Literal::simple(format!("{}b", "a".repeat(size - 1))).into(),
        ];
        let bound = [
            Literal::simple("a".repeat(size)).into(),
            Literal::simple("b").into(),
        ];
        for (op, args, invocation) in [
            // An argument work poll covers the tag. The next check is at the decoder.
            ("contains", &tagged, 2),
            ("equal", &equal_args, 3),
            // Two argument work polls and the string validation polls precede comparison.
            (
                "equal",
                &equal_args,
                2 * (size / super::RANGE_POLL_STEP) + 1,
            ),
            ("stringConcat", &bound, 4),
        ] {
            let limits = cancel_on(invocation);
            let s = super::Scratch {
                meter: &meter,
                limits: &limits,
                work: Default::default(),
            };
            assert!(
                matches!(
                    super::eval_builtin(&builtin(op), args, &binding, &s),
                    Err(super::Error::Cancelled)
                ),
                "{op} cancellation at poll {invocation}"
            );
            assert_eq!(meter.live(), 0);
        }

        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        let (tagged_result, grant) =
            super::eval_builtin(&builtin("contains"), &tagged, &binding, &s)
                .unwrap()
                .unwrap();
        assert!(matches!(tagged_result, builtins::EvalResult::False));
        assert!(s.work.get() >= tag.len());
        drop(grant);
        let (compared, grant) =
            super::eval_builtin(&builtin("lessThan"), &equal_args, &binding, &s)
                .unwrap()
                .unwrap();
        assert!(matches!(compared, builtins::EvalResult::True));
        drop(grant);
        assert_eq!(meter.live(), 0);

        let x = SwrlVariable::new(ex("x"));
        let v = SwrlVariable::new(ex("v"));
        let fold = DlSafeRule::new(
            vec![
                SwrlAtom::DataPropertyAtom(
                    DataProperty::new(ex("p")),
                    x.clone().into(),
                    v.clone().into(),
                ),
                SwrlAtom::BuiltInAtom(builtin("equal"), vec![v.into(), equal_args[0].clone()]),
            ],
            vec![SwrlAtom::ClassAtom(super::C::Class(cls("D")), x.into())],
        );
        let limits = cancel_on(2);
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        {
            let mut held = super::Held::new(&meter);
            assert!(matches!(
                super::fold_unary_data_vars(&fold, &mut held, &s),
                Err(super::Error::Cancelled)
            ));
        }
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_long_literal_values_remain_decidable() {
        use crate::model::Iri;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let hex = |lex| Literal::typed(lex, &format!("{}hexBinary", crate::vocab::XSD));
        let b64 = |lex| Literal::typed(lex, &format!("{}base64Binary", crate::vocab::XSD));
        let uri = |lex| Literal::typed(lex, &format!("{}anyURI", crate::vocab::XSD));
        let equal = Iri::new(format!("{}equal", crate::vocab::SWRLB)).unwrap();
        let size = super::dtval::MAX_DIGITS;
        let text = "a".repeat(size + 1);
        let lang = Literal::lang(&text, "en").unwrap();
        let tagged_plain = Literal::typed(format!("{text}@EN"), crate::vocab::RDF_PLAIN_LITERAL);
        let base64 = "AQID".repeat(size / 4);
        let spaced = "A Q I D ".repeat(size / 4);
        let cases = [
            (
                hex("aB".repeat(size / 2 + 1)),
                hex("Ab".repeat(size / 2 + 1)),
                Some(true),
            ),
            (
                b64(format!("{base64}AQ==")),
                b64(format!("{spaced}A Q = =")),
                Some(true),
            ),
            (
                b64(format!("{base64}AR==")),
                b64(format!("{base64}AQ==")),
                None,
            ),
            (
                b64(format!("{base64}  AQ==")),
                b64(format!("{base64}AQ==")),
                None,
            ),
            (
                b64(format!("{base64}AQ==AAAA")),
                b64(format!("{base64}AQ==")),
                None,
            ),
            (lang.clone(), tagged_plain, Some(true)),
            (lang, Literal::lang(&text, "fr").unwrap(), Some(false)),
            (uri(text.clone()), uri(format!("{text}b")), Some(false)),
            (
                Literal::typed(format!("<a>{text}</a>"), crate::vocab::RDF_XML_LITERAL),
                Literal::typed(format!("<a>{text}</a>"), crate::vocab::RDF_XML_LITERAL),
                Some(true),
            ),
        ];
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let binding = super::Binding::default();
        for (left, right, expected) in cases {
            let s = super::Scratch {
                meter: &meter,
                limits: &limits,
                work: Default::default(),
            };
            let args = [left.into(), right.into()];
            let (result, grant) = super::eval_builtin(&equal, &args, &binding, &s)
                .unwrap()
                .unwrap();
            let actual = match result {
                builtins::EvalResult::True => Some(true),
                builtins::EvalResult::False => Some(false),
                builtins::EvalResult::Unknown => None,
                _ => panic!("unexpected result"),
            };
            assert_eq!(actual, expected);
            drop(grant);
            assert_eq!(meter.live(), 0);
        }

        let large_hex = hex("ab".repeat(size));
        let args = [large_hex.clone().into(), large_hex.into()];
        let polls = AtomicUsize::new(0);
        let limits = Limits {
            // Two argument intake checks, then two checkpoints inside the first decoder.
            cancelled: Some(Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) >= 3)),
            ..Limits::default()
        };
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        assert!(matches!(
            super::eval_builtin(&equal, &args, &binding, &s),
            Err(super::Error::Cancelled)
        ));
        assert_eq!(meter.live(), 0);

        for pairs in [size / 2, size / 2 + 1] {
            let left = "aB".repeat(pairs);
            let right = "Ab".repeat(pairs);
            for atom in [
                format!(
                    r#"BuiltInAtom(swrlb:equal "{left}"^^xsd:hexBinary "{right}"^^xsd:hexBinary)"#
                ),
                format!(r#"DataRangeAtom(xsd:hexBinary "{left}"^^xsd:hexBinary)"#),
            ] {
                let (classify, excluded) = run_ofn_ex(
                    &format!("DLSafeRule(Body({atom}) Head())"),
                    Limits::default(),
                );
                assert!(classify.complete);
                assert_eq!(classify.consistency, Consistency::Inconsistent);
                assert!(excluded.is_empty());
            }
        }
    }

    fn scratch<'a>(meter: &'a super::Meter<'a>, limits: &'a Limits) -> super::Scratch<'a> {
        super::Scratch {
            meter,
            limits,
            work: Default::default(),
        }
    }

    #[test]
    fn swrl_float_enumeration_and_comparison_agree_with_parser() {
        use crate::model::Iri;
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let equal = Iri::new(format!("{}equal", crate::vocab::SWRLB)).unwrap();
        let dt = format!("{}double", crate::vocab::XSD);
        let lex = format!("0.{}1e655360", "0".repeat(655_359));
        assert_eq!(lex.parse::<f64>().unwrap(), 0.0);
        let long = Literal::typed(lex, &dt);
        let point = super::R::OneOf(BTreeSet::from([long.clone()]));
        let cache = std::cell::RefCell::new(
            super::DataRangeCache::new(Default::default(), &scratch(&meter, &limits)).unwrap(),
        );
        for (spelling, expected) in [("0", true), ("1", false)] {
            let lit = Literal::typed(spelling, &dt);
            let s = scratch(&meter, &limits);
            assert_eq!(
                builtins::eval_data_range(&point, &lit, &cache, &s).unwrap(),
                Some(expected)
            );
            let baseline = meter.live();
            let args = [long.clone().into(), lit.into()];
            let (result, grant) =
                super::eval_builtin(&equal, &args, &super::Binding::default(), &s)
                    .unwrap()
                    .unwrap();
            assert!(matches!(
                (result, expected),
                (builtins::EvalResult::True, true) | (builtins::EvalResult::False, false)
            ));
            drop(grant);
            assert_eq!(meter.live(), baseline);
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_xml_strict_value_parity() {
        use sparkles_ontology::xml_literal::{lexical, xml_literal_value};
        let xml = |s: &str| Literal::typed(s, crate::vocab::RDF_XML_LITERAL);
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        for spelling in [
            "",
            "<a></a>",
            r#"<é xmlns="urn:n" a="1"></é>"#,
            "&lt;",
            "<a/>",
            "<a></b>",
            r#"<a xmlns="relative"></a>"#,
            "&#60;",
            "\u{1}",
        ] {
            let valid = lexical(spelling);
            let lit = xml(spelling);
            let s = scratch(&meter, &limits);
            assert_eq!(
                super::dtval::of_literal(&lit).ok(),
                valid.then(|| super::DVal::Xml(spelling.to_owned()))
            );
            if valid {
                assert!(
                    matches!(xml_literal_value(spelling),Some(std::borrow::Cow::Borrowed(s)) if s==spelling)
                );
            }
            assert_eq!(
                builtins::metered_eq(&lit, &lit, &s).unwrap(),
                valid.then_some(true)
            );
            assert_eq!(
                builtins::metered_eq(&lit, &Literal::simple(spelling), &s).unwrap(),
                valid.then_some(false)
            );
            let point = super::R::OneOf(BTreeSet::from([lit.clone()]));
            let cache = std::cell::RefCell::new(
                super::DataRangeCache::new(Default::default(), &scratch(&meter, &limits)).unwrap(),
            );
            assert_eq!(
                builtins::eval_data_range(&point, &xml("<miss></miss>"), &cache, &s).unwrap(),
                valid.then_some(false)
            );
            assert_eq!(
                builtins::eval_data_range(&point, &lit, &cache, &s).unwrap(),
                valid.then_some(true)
            );
            drop(cache);
            assert_eq!(meter.live(), 0);
        }
    }

    fn check_xml_cancellation(one_of: bool) {
        use crate::model::{Datatype, Iri};
        use sparkles_ontology::xml_literal::{lexical_checked, lexical_scratch_checked};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        };
        // The empty tag after the long comment fails only in the canonical pass.
        let text = format!("<!--{}--><a/>", "x".repeat(96 << 10));
        let mut estimate_polls = 0;
        let bytes = lexical_scratch_checked(&text, &mut |_| {
            estimate_polls += 1;
            Ok::<_, ()>(())
        })
        .unwrap();
        let mut lexical_polls = 0;
        assert!(
            !lexical_checked(&text, &mut |_| {
                lexical_polls += 1;
                Ok::<_, ()>(())
            })
            .unwrap()
        );
        assert!(estimate_polls > 32 && lexical_polls > 32);
        let lit = Literal::typed(text, crate::vocab::RDF_XML_LITERAL);
        let equal = Iri::new(format!("{}equal", crate::vocab::SWRLB)).unwrap();
        for (cut, parser_started) in [
            (12, false),
            (estimate_polls + 12, true),
            (estimate_polls + lexical_polls - 12, true),
        ] {
            let admitted = AtomicBool::new(false);
            let admit = |amount| {
                if amount >= bytes {
                    admitted.store(true, Relaxed);
                }
                true
            };
            let meter = super::Meter::new(Some(&admit));
            let calls = AtomicUsize::new(0);
            let limits = Limits {
                cancelled: Some(Arc::new(move || calls.fetch_add(1, Relaxed) == cut)),
                ..Default::default()
            };
            let s = scratch(&meter, &limits);
            let retry = Limits::default();
            if one_of {
                let name = Datatype::new(ex("xml"));
                let defs = super::Defs::new(
                    [(
                        name.clone(),
                        Arc::new(super::R::OneOf(BTreeSet::from([lit.clone()]))),
                    )]
                    .into_iter()
                    .collect(),
                );
                let mut cache = super::DataRangeCache::new(defs, &scratch(&meter, &retry)).unwrap();
                let range = super::R::Datatype(name);
                let baseline = meter.live();
                assert!(matches!(
                    cache.compile(&range, &s),
                    Err(super::Error::Cancelled)
                ));
                assert_eq!(meter.live(), baseline);
                assert_eq!(admitted.load(Relaxed), parser_started);
                assert!(
                    cache
                        .compile(&range, &scratch(&meter, &retry))
                        .unwrap()
                        .is_none()
                );
            } else {
                let args = [lit.clone().into(), Literal::simple("other").into()];
                assert!(matches!(
                    super::eval_builtin(&equal, &args, &Default::default(), &s),
                    Err(super::Error::Cancelled)
                ));
                assert_eq!(admitted.load(Relaxed), parser_started);
                assert_eq!(meter.live(), 0);
                let (result, grant) = super::eval_builtin(
                    &equal,
                    &args,
                    &Default::default(),
                    &scratch(&meter, &retry),
                )
                .unwrap()
                .unwrap();
                assert!(matches!(result, builtins::EvalResult::Unknown));
                drop(grant);
            }
            assert_eq!(meter.live(), 0);
        }
    }

    #[test]
    fn swrl_xml_builtin_stops_inside_estimate_and_recognition() {
        check_xml_cancellation(false);
    }

    #[test]
    fn swrl_xml_one_of_stops_inside_estimate_and_recognition() {
        check_xml_cancellation(true);
    }

    #[test]
    fn swrl_xml_scratch_is_serial_and_released_on_refusal() {
        use crate::model::{Datatype, Iri};
        use sparkles_ontology::xml_literal::lexical_scratch_checked;
        use std::{cell::Cell, sync::Arc};
        let text = format!("<a>{}</a>", "x".repeat(64 << 10));
        let xml = Literal::typed(&text, crate::vocab::RDF_XML_LITERAL);
        let bytes = lexical_scratch_checked(&text, &mut |_| Ok::<_, ()>(())).unwrap();
        let cap = Cell::new(bytes - 1);
        let admit = |n| n <= cap.get();
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let equal = Iri::new(format!("{}equal", crate::vocab::SWRLB)).unwrap();
        let args = [xml.clone().into(), xml.clone().into()];
        assert!(matches!(
            super::eval_builtin(
                &equal,
                &args,
                &Default::default(),
                &scratch(&meter, &limits)
            ),
            Err(super::Error::Memory { .. })
        ));
        assert_eq!(meter.live(), 0);
        cap.set(bytes + 1024);
        let (result, grant) = super::eval_builtin(
            &equal,
            &args,
            &Default::default(),
            &scratch(&meter, &limits),
        )
        .unwrap()
        .unwrap();
        assert!(matches!(result, builtins::EvalResult::True));
        drop(grant);
        assert_eq!(meter.live(), 0);

        let second = Literal::typed(text.replace('x', "y"), crate::vocab::RDF_XML_LITERAL);
        let name = Datatype::new(ex("xml"));
        let defs = super::Defs::new(
            [(
                name.clone(),
                Arc::new(super::R::OneOf(BTreeSet::from([
                    xml.clone(),
                    second,
                    Literal::simple("other"),
                ]))),
            )]
            .into_iter()
            .collect(),
        );
        let range = super::R::Datatype(name);
        cap.set(usize::MAX);
        let cache = std::cell::RefCell::new(
            super::DataRangeCache::new(defs, &scratch(&meter, &limits)).unwrap(),
        );
        let baseline = meter.live();
        // Room for the first point and parser individually, but not the next
        // parser beside the first retained payload.
        cap.set(baseline + bytes + text.len() / 2);
        assert!(matches!(
            cache
                .borrow_mut()
                .compile(&range, &scratch(&meter, &limits)),
            Err(super::Error::Memory { .. })
        ));
        assert_eq!(meter.live(), baseline);
        cap.set(usize::MAX);
        cache
            .borrow_mut()
            .compile(&range, &scratch(&meter, &limits))
            .unwrap()
            .unwrap();
        let steady = meter.live();
        assert_eq!(
            builtins::eval_data_range(&range, &xml, &cache, &scratch(&meter, &limits)).unwrap(),
            Some(true)
        );
        assert_eq!(meter.live(), steady);
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_xml_point_grant_spans_membership_storage_growth() {
        use super::dtcheck::range::Nf;
        use crate::model::Datatype;
        use std::{cell::Cell, sync::Arc};

        // Character data without tags validates with zero parser heap. That
        // isolates the overlap of the decoded XML and the growing range vector.
        let xml = Literal::typed("a".repeat(64 << 10), crate::vocab::RDF_XML_LITERAL);
        let payload = xml.value().len();
        assert_eq!(
            sparkles_ontology::xml_literal::lexical_scratch_checked(xml.value(), &mut |_| {
                Ok::<_, ()>(())
            })
            .unwrap(),
            0
        );
        let name = Datatype::new(ex("xmlPoint"));
        let defs = super::Defs::new(
            [(
                name.clone(),
                Arc::new(super::R::OneOf(BTreeSet::from([xml.clone()]))),
            )]
            .into_iter()
            .collect(),
        );
        let cap = Cell::new(usize::MAX);
        let last_admitted = Cell::new(0);
        let refused = Cell::new(0);
        let admit = |bytes| {
            if bytes > cap.get() {
                refused.set(bytes);
                false
            } else {
                last_admitted.set(bytes);
                true
            }
        };
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let cache = std::cell::RefCell::new(
            super::DataRangeCache::new(defs, &scratch(&meter, &limits)).unwrap(),
        );
        let baseline = meter.live();
        let forms = cache.borrow().ranges.bytes();
        let staging = size_of::<super::DVal>() + 5;
        cap.set(baseline + staging + payload + size_of::<Nf>());
        let range = super::R::Datatype(name);
        assert!(matches!(
            cache
                .borrow_mut()
                .compile(&range, &scratch(&meter, &limits)),
            Err(super::Error::Memory { .. })
        ));
        assert!(last_admitted.get() >= baseline + payload);
        assert_eq!(refused.get() - last_admitted.get(), 4 * size_of::<Nf>());
        assert_eq!(cache.borrow().ranges.bytes(), forms);
        assert!(cache.borrow().memo.is_empty());
        assert_eq!(meter.live(), baseline);

        cap.set(usize::MAX);
        assert_eq!(
            builtins::eval_data_range(&range, &xml, &cache, &scratch(&meter, &limits)).unwrap(),
            Some(true)
        );
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_xml_work_decline_retries_without_memoizing_a_negative() {
        use crate::model::{Datatype, Iri};
        use std::sync::Arc;
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let xml = Literal::typed(
            format!("<a>{}</a>", "Ω".repeat(32 << 10)),
            crate::vocab::RDF_XML_LITERAL,
        );
        let name = Datatype::new(ex("xml"));
        let defs = super::Defs::new(
            [(
                name.clone(),
                Arc::new(super::R::OneOf(BTreeSet::from([xml.clone()]))),
            )]
            .into_iter()
            .collect(),
        );
        let range = super::R::Datatype(name);
        let mut cache = super::DataRangeCache::new(defs, &scratch(&meter, &limits)).unwrap();
        let before = meter.live();
        let s = scratch(&meter, &limits);
        // Intake fits. Recognition crosses the remaining budget while revisiting the spelling.
        s.work
            .set(super::SWRL_WORK_BUDGET - super::literal_payload(&xml) - 4096);
        assert!(cache.compile(&range, &s).unwrap().is_none());
        assert!(s.work.get() > super::SWRL_WORK_BUDGET);
        assert!(cache.memo.is_empty());
        assert_eq!(meter.live(), before);
        assert!(
            cache
                .compile(&range, &scratch(&meter, &limits))
                .unwrap()
                .is_some()
        );
        drop(cache);
        assert_eq!(meter.live(), 0);
        let plain = Literal::simple("a");
        let ceiling = super::SWRL_WORK_BUDGET
            - super::literal_payload(&xml)
            - super::literal_payload(&plain)
            - 4096;
        let args = [xml.into(), plain.into()];
        let equal = Iri::new(format!("{}equal", crate::vocab::SWRLB)).unwrap();
        let s = scratch(&meter, &limits);
        s.work.set(ceiling);
        assert!(
            super::eval_builtin(&equal, &args, &Default::default(), &s)
                .unwrap()
                .is_none()
        );
        assert!(s.work.get() > super::SWRL_WORK_BUDGET);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_indexed_warm_points_share_work_budget() {
        use crate::model::Datatype;
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let prefix = "a".repeat(8188);
        let probe = Literal::simple(format!("{prefix}00ff"));
        let miss = Literal::simple(format!("{prefix}0100"));
        for exclude in [false, true] {
            let points = super::R::OneOf(
                (0..256)
                    .map(|i| Literal::simple(format!("{prefix}{i:04x}")))
                    .collect(),
            );
            let definition = if exclude {
                super::R::ComplementOf(Box::new(points))
            } else {
                points
            };
            let name = Datatype::new(ex("points"));
            let defs = super::Defs::new(
                [(name.clone(), std::sync::Arc::new(definition))]
                    .into_iter()
                    .collect(),
            );
            let range = super::R::Datatype(name);
            let cache = std::cell::RefCell::new(
                super::DataRangeCache::new(defs, &scratch(&meter, &limits)).unwrap(),
            );
            cache
                .borrow_mut()
                .compile(&range, &scratch(&meter, &limits))
                .unwrap()
                .unwrap();
            let baseline = meter.live();
            let s = scratch(&meter, &limits);
            for _ in 0..8 {
                assert_eq!(
                    builtins::eval_data_range(&range, &probe, &cache, &s).unwrap(),
                    Some(!exclude)
                );
            }
            assert_eq!(
                builtins::eval_data_range(&range, &miss, &cache, &s).unwrap(),
                Some(exclude)
            );
            // At most nine comparisons per probe plus the input and string-cell scans.
            assert!(s.work.get() < 9 * 12 * 8192);
            let fresh = scratch(&meter, &limits);
            assert_eq!(
                builtins::eval_data_range(&range, &probe, &cache, &fresh).unwrap(),
                Some(!exclude)
            );
            assert_eq!(meter.live(), baseline);
            drop(cache);
            assert_eq!(meter.live(), 0);
        }
    }

    #[test]
    fn swrl_cold_range_refusal_keeps_only_admitted_forms() {
        let cap = std::cell::Cell::new(usize::MAX);
        let admit = |bytes| bytes <= cap.get();
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let mut cache =
            super::DataRangeCache::new(Default::default(), &scratch(&meter, &limits)).unwrap();
        let baseline = meter.live();
        let native = |cache: &super::DataRangeCache<'_>| cache.ranges.bytes();
        let before = native(&cache);
        let prefix = "a".repeat((128 << 10) - 1);
        let range = super::R::IntersectionOf(
            (0..8)
                .map(|i| super::R::OneOf(BTreeSet::from([Literal::simple(format!("{prefix}{i}"))])))
                .collect(),
        );

        cap.set(baseline + (768 << 10));
        let (refused, allocated) =
            super::a1_probe_alloc::measure(|| cache.compile(&range, &scratch(&meter, &limits)));
        assert!(matches!(refused, Err(super::Error::Memory { .. })));
        assert!(allocated.peak <= cap.get() - baseline, "{allocated:?}");
        let kept = native(&cache) - before;
        assert!(kept >= 128 << 10);
        assert_eq!(meter.live(), baseline + kept);
        assert!(meter.live() <= cap.get());
        assert!(cache.memo.is_empty());

        cap.set(usize::MAX);
        assert_eq!(
            cache.compile(&range, &scratch(&meter, &limits)).unwrap(),
            Some(super::Ranges::EMPTY)
        );
        assert!(meter.live() >= baseline + native(&cache) - before);
        let warm = meter.live();
        assert_eq!(
            cache.compile(&range, &scratch(&meter, &limits)).unwrap(),
            Some(super::Ranges::EMPTY)
        );
        assert_eq!(meter.live(), warm);
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_cold_named_points_charge_comparison_work() {
        use crate::model::Datatype;

        let prefix = "a".repeat(8188);
        let range = super::R::OneOf(
            (0..1024)
                .map(|i| Literal::simple(format!("{prefix}{i:04x}")))
                .collect(),
        );
        let name = Datatype::new(ex("widePoints"));
        let defs = super::Defs::new(
            [(name.clone(), std::sync::Arc::new(range))]
                .into_iter()
                .collect(),
        );
        let range = super::R::Datatype(name);
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let mut cache = super::DataRangeCache::new(defs, &scratch(&meter, &limits)).unwrap();
        let baseline = meter.live();
        let form_bytes = cache.ranges.bytes();
        for _ in 0..2 {
            let s = scratch(&meter, &limits);
            assert!(matches!(
                cache.compile_checked(&range, &s),
                Err(super::WorkStop::Declined)
            ));
            assert!(s.work.get() > super::SWRL_WORK_BUDGET);
            assert!(cache.memo.is_empty());
            assert_eq!(cache.ranges.bytes(), form_bytes);
            assert_eq!(meter.live(), baseline);
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_collision_storage_refusal_releases_constructor_grants() {
        use crate::model::Datatype;
        use std::cell::Cell;
        use std::sync::Arc;

        let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
        let defs = super::Defs::new(
            (0..56)
                .map(|i| {
                    let name = format!("urn:membership:{}{i:02}{}", "a".repeat(48), "z".repeat(48));
                    (Datatype::new(name), Arc::clone(&boolean))
                })
                .collect(),
        );
        // Refuse the collision arrays only, after admission of the source and entries.
        let initial = defs.map_bytes()
            + super::MembershipDefs::storage_bytes(defs.map().len())
            + size_of::<super::Ranges>()
            + super::Ranges::membership_bytes();
        let cap = Cell::new(initial);
        let admit = |n| n <= cap.get();
        let limits = Limits::default();
        let meter = super::Meter::new(Some(&admit));
        let s = scratch(&meter, &limits);
        assert!(matches!(
            super::DataRangeCache::new(defs.clone(), &s),
            Err(super::WorkStop::Error(super::Error::Memory { .. }))
        ));
        assert_eq!(meter.peak(), initial);
        assert_eq!(meter.live(), 0);
        cap.set(usize::MAX);
        let mut cache = super::DataRangeCache::new(defs, &s).unwrap();
        assert!(meter.live() > initial);
        let name = Datatype::new(format!(
            "urn:membership:{}52{}",
            "a".repeat(48),
            "z".repeat(48)
        ));
        let rid = cache
            .compile_checked(&super::R::Datatype(name), &s)
            .unwrap()
            .unwrap();
        assert!(
            cache
                .contains_checked(rid, &super::DVal::Bool(true), &s)
                .unwrap()
        );
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_two_label_splits_share_one_work_budget() {
        check_sparse_labels(720, 32, 96, 0);
    }

    #[test]
    fn swrl_uniform_misses_leave_work_for_supported_hits() {
        check_sparse_labels(5200, 9, 72, 3);
    }

    fn check_sparse_labels(groups: usize, count: usize, width: usize, misses: usize) {
        use crate::model::Datatype;
        use std::sync::Arc;
        let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
        let mut definitions = Vec::new();
        let mut probes = Vec::new();
        for g in 0..groups {
            let mut template = vec![b'A'; width];
            template[..15].copy_from_slice(b"urn:membership:");
            template[16..20].copy_from_slice(format!("{g:04}").as_bytes());
            let name = |offset: usize, byte: u8| {
                let mut bytes = template.clone();
                bytes[offset] = byte;
                Datatype::new(String::from_utf8(bytes).unwrap())
            };
            for i in 0..misses {
                probes.push((super::R::Datatype(name(32 + i, b'C')), false));
            }
            for i in 0..count {
                let member = if misses == 0 {
                    name(32 + i, b'C')
                } else if i == 0 {
                    name(35, b'C')
                } else {
                    name(36, b'A' + i as u8)
                };
                if misses == 0 || i == 0 {
                    probes.push((super::R::Datatype(member.clone()), true));
                }
                definitions.push((member, Arc::clone(&boolean)));
            }
        }
        let limits = Limits::default();
        let meter = super::Meter::new(None);
        let s = scratch(&meter, &limits);
        let mut cache =
            super::DataRangeCache::new(super::Defs::new(definitions.into_iter().collect()), &s)
                .unwrap();
        for (i, (probe, exists)) in probes.iter().enumerate() {
            let result = cache
                .compile_checked(probe, &s)
                .unwrap_or_else(|err| panic!("probe {i}, {} work units: {err:?}", s.work.get()));
            assert_eq!(result.is_some(), *exists);
            if let Some(rid) = result {
                assert!(
                    cache
                        .contains_checked(rid, &super::DVal::Bool(true), &s)
                        .unwrap()
                );
            }
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_skewed_uniform_misses_leave_work_for_supported_hits() {
        use crate::model::Datatype;
        use std::sync::Arc;
        let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
        let mut definitions = Vec::new();
        let mut probes = Vec::new();
        for g in 0..100 {
            let name = |i: usize, miss: bool| {
                let mut b = vec![b'A'; 72];
                b[..15].copy_from_slice(b"urn:membership:");
                b[16..20].copy_from_slice(format!("{g:04}").as_bytes());
                b[35..40].copy_from_slice(format!("{i:05}").as_bytes());
                if miss {
                    b[if i % 4 == 1 { 33 } else { 32 }] = b'C';
                }
                Datatype::new(String::from_utf8(b).unwrap())
            };
            for i in 0..11 {
                definitions.push((name(i, false), Arc::clone(&boolean)));
            }
            for i in 0..960 {
                probes.push((super::R::Datatype(name(i, true)), false));
            }
            probes.push((super::R::Datatype(name(0, false)), true));
        }
        let limits = Limits::default();
        let meter = super::Meter::new(None);
        let s = scratch(&meter, &limits);
        let mut cache =
            super::DataRangeCache::new(super::Defs::new(definitions.into_iter().collect()), &s)
                .unwrap();
        for (i, (probe, exists)) in probes.iter().enumerate() {
            let result = cache
                .compile_checked(probe, &s)
                .unwrap_or_else(|err| panic!("probe {i}, {} work units: {err:?}", s.work.get()));
            assert_eq!(result.is_some(), *exists);
            if let Some(rid) = result {
                assert!(
                    cache
                        .contains_checked(rid, &super::DVal::Bool(true), &s)
                        .unwrap()
                );
            }
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_interleaved_hits_leave_room_for_nested_union_fallback() {
        // A hit every 16 misses interrupts partial progress. On the
        // seventeenth miss the next hit lands exactly when a scan is due.
        for period in [16, 17] {
            use crate::model::Datatype;
            use std::sync::Arc;

            let name = |i: usize, offset: usize| {
                let mut b = vec![b'A'; 512];
                b[..15].copy_from_slice(b"urn:membership:");
                b[35..40].copy_from_slice(format!("{i:05}").as_bytes());
                if offset != 0 {
                    b[offset] = b'C';
                }
                Datatype::new(String::from_utf8(b).unwrap())
            };
            let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
            let short = Datatype::new("urn:alpha");
            let mut definitions = vec![(short.clone(), Arc::clone(&boolean))];
            for i in 0..9 {
                definitions.push((name(i, 0), Arc::clone(&boolean)));
            }
            let limits = Limits::default();
            let meter = super::Meter::new(None);
            let s = scratch(&meter, &limits);
            let cache = std::cell::RefCell::new(
                super::DataRangeCache::new(super::Defs::new(definitions.into_iter().collect()), &s)
                    .unwrap(),
            );
            let lit = Literal::typed("true", crate::vocab::XSD_BOOLEAN);
            for i in 0usize..16_000 {
                let offset = if i < 96 { [32, 33, 32, 34][i % 4] } else { 33 };
                let hit = if i >= 96 && (i - 96) % period == 0 {
                    name(0, 0)
                } else {
                    short.clone()
                };
                let range = super::R::UnionOf(BTreeSet::from([
                    super::R::Datatype(hit),
                    super::R::Datatype(name(i, offset)),
                ]));
                assert_eq!(
                    builtins::eval_data_range(&range, &lit, &cache, &s).unwrap(),
                    Some(true),
                    "period {period}, probe {i}, {} units",
                    s.work.get()
                );
            }
            drop(cache);
            assert_eq!(meter.live(), 0);
        }
    }

    fn check_nested_rotation(
        count: usize,
        digits: usize,
        stride: usize,
        probe: impl Fn(usize) -> (usize, bool),
    ) {
        use crate::model::Datatype;
        use std::sync::Arc;

        let name = |i: usize, offset: usize| {
            let mut b = vec![b'A'; 512];
            b[..15].copy_from_slice(b"urn:membership:");
            b[digits..digits + 5].copy_from_slice(format!("{i:05}").as_bytes());
            if offset != 0 {
                b[offset] = b'C';
            }
            Datatype::new(String::from_utf8(b).unwrap())
        };
        let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
        let short = Datatype::new("urn:alpha");
        let mut definitions = vec![(short.clone(), Arc::clone(&boolean))];
        for i in 0..count {
            definitions.push((name(i * stride, 0), Arc::clone(&boolean)));
        }
        let limits = Limits::default();
        let meter = super::Meter::new(None);
        let s = scratch(&meter, &limits);
        let cache = std::cell::RefCell::new(
            super::DataRangeCache::new(super::Defs::new(definitions.into_iter().collect()), &s)
                .unwrap(),
        );
        let lit = Literal::typed("true", crate::vocab::XSD_BOOLEAN);
        for i in 0usize..16_000 {
            let (offset, member) = probe(i);
            let hit = if member { name(0, 0) } else { short.clone() };
            let range = super::R::UnionOf(BTreeSet::from([
                super::R::Datatype(hit),
                super::R::Datatype(name(i, offset)),
            ]));
            assert_eq!(
                builtins::eval_data_range(&range, &lit, &cache, &s).unwrap(),
                Some(true),
                "count {count}, digits {digits}, probe {i}, {} units",
                s.work.get()
            );
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_rotating_blocks_leave_room_for_nested_union_fallback() {
        // A block lasts just long enough to replace the proof needed next.
        // Also shift the entire rotation away from the promotion pair.
        for (digits, offsets) in [
            (35, &[33, 32, 34][..]),
            (475, &[35, 36, 37, 38, 39, 40][..]),
        ] {
            check_nested_rotation(9, digits, 1, |i| {
                if i < 96 {
                    return ([32, 33, 32, 34][i % 4], false);
                }
                (
                    offsets[((i - 96) / 19) % offsets.len()],
                    i.is_multiple_of(16),
                )
            });
        }
    }

    #[test]
    fn swrl_skewed_nested_rotation_keeps_the_dominant_proof() {
        // The two rare offsets coincide with the full checks. Retaining
        // their proofs lets the dominant offset earn a check of its own.
        for interleave in [false, true] {
            check_nested_rotation(15, 37, 1, |i| {
                if i < 141 {
                    return (if i % 10 == 4 { 34 } else { 32 + i % 2 }, false);
                }
                let phase = (i - 141) % 35;
                let offset = match phase {
                    17 => 35,
                    34 => 36,
                    _ => 34,
                };
                (offset, interleave && phase == 1)
            });
        }
    }

    #[test]
    fn swrl_saved_rejection_before_variable_misses() {
        // The saved proof at 33 removes one hash or one per block.
        // Every seventeenth remaining miss differs at a variable digit,
        // while the other sixteen differ at the uniform byte just before it.
        for repeat in [false, true] {
            check_nested_rotation(31, 36, 1000, |i| {
                let offset = match i {
                    0..=224 => 32 + i % 2,
                    225..=242 => 34,
                    _ if repeat => match (i - 243) % 18 {
                        0 => 36,
                        1 => 33,
                        _ => 35,
                    },
                    243 => 33,
                    _ if (i - 244).is_multiple_of(17) => 36,
                    _ => 35,
                };
                (offset, false)
            });
        }
    }

    #[test]
    fn swrl_periodic_groups_share_the_recovery_budget() {
        use crate::model::Datatype;
        use std::sync::Arc;

        let name = |g: usize, i: usize, offset: usize| {
            let mut b = vec![b'A'; 512];
            b[..15].copy_from_slice(b"urn:membership:");
            b[16..18].copy_from_slice(format!("{g:02}").as_bytes());
            b[36..41].copy_from_slice(format!("{i:05}").as_bytes());
            if offset != 0 {
                b[offset] = b'C';
            }
            Datatype::new(String::from_utf8(b).unwrap())
        };
        // Every group pays for its own recovery from a variable first
        // digit. The 34-probe period can put the rising checks on the
        // same burst in every group under the shared evaluator cap.
        // Also delay the periodic stream until after the run of four.
        for (burst, phase, delay) in [
            (8usize, 0usize, 0usize),
            (9, 0, 0),
            (8, 17, 0),
            (9, 17, 0),
            (9, 17, 225),
        ] {
            let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
            let short = Datatype::new("urn:alpha");
            let mut defs = vec![(short.clone(), Arc::clone(&boolean))];
            for g in 0..12 {
                for i in 0..31 {
                    defs.push((name(g, i * 1000, 0), Arc::clone(&boolean)));
                }
            }
            let limits = Limits::default();
            let meter = super::Meter::new(None);
            let s = scratch(&meter, &limits);
            let cache = std::cell::RefCell::new(
                super::DataRangeCache::new(super::Defs::new(defs.into_iter().collect()), &s)
                    .unwrap(),
            );
            let lit = Literal::typed("true", crate::vocab::XSD_BOOLEAN);
            for p in 0usize..16_000 {
                let (g, i) = (p % 12, p / 12);
                let offset = match i {
                    0..=224 => 32 + i % 2,
                    225..=242 => 34,
                    243 => 33,
                    _ if i < 244 + delay || (i - 244 + 34 - phase) % 34 < burst => 36,
                    _ => 35,
                };
                let range = super::R::UnionOf(BTreeSet::from([
                    super::R::Datatype(short.clone()),
                    super::R::Datatype(name(g, i, offset)),
                ]));
                assert_eq!(
                    builtins::eval_data_range(&range, &lit, &cache, &s).unwrap(),
                    Some(true),
                    "burst {burst}, phase {phase}, delay {delay}, probe {p}, {} units",
                    s.work.get()
                );
            }
            drop(cache);
            assert_eq!(meter.live(), 0);
        }
    }

    #[test]
    fn swrl_sparse_hits_in_many_collision_groups_share_one_work_budget() {
        use crate::model::Datatype;
        use std::sync::Arc;

        let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
        let mut definitions = Vec::new();
        let mut probes = Vec::new();
        for g in 0..48 {
            for i in 0..1000 {
                let mut bytes = vec![b'A'; 256];
                bytes[..15].copy_from_slice(b"urn:membership:");
                bytes[16..18].copy_from_slice(format!("{g:02}").as_bytes());
                // Each requested spelling has its own bit before the numeric ID.
                if i < 40 {
                    bytes[40 + i] = b'C';
                }
                bytes[100..103].copy_from_slice(format!("{i:03}").as_bytes());
                let name = Datatype::new(String::from_utf8(bytes).unwrap());
                if i < 40 {
                    probes.push(super::R::Datatype(name.clone()));
                }
                definitions.push((name, Arc::clone(&boolean)));
            }
        }
        let limits = Limits::default();
        let meter = super::Meter::new(None);
        let s = scratch(&meter, &limits);
        let mut cache =
            super::DataRangeCache::new(super::Defs::new(definitions.into_iter().collect()), &s)
                .unwrap();
        for (i, probe) in probes.iter().enumerate() {
            let rid = cache
                .compile_checked(probe, &s)
                .unwrap_or_else(|err| panic!("probe {i}, {} work units: {err:?}", s.work.get()))
                .unwrap();
            assert!(
                cache
                    .contains_checked(rid, &super::DVal::Bool(true), &s)
                    .unwrap()
            );
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_sparse_spelling_differences_share_one_work_budget() {
        for width in [896, 1120] {
            check_spelling_groups(1, 4000, width, |bytes, i| {
                bytes[64 + i / 5] ^= 1 << (1 + i % 5);
            });
        }
    }

    #[test]
    fn swrl_dense_aliases_across_chunk_boundaries() {
        for offset in [64, 1024] {
            check_spelling_groups(80, 32, 2048, |bytes, i| bytes[offset + i] = b'C');
        }
    }

    fn check_spelling_groups(
        groups: usize,
        count: usize,
        width: usize,
        mark: impl Fn(&mut [u8], usize),
    ) {
        use crate::model::Datatype;
        use std::sync::Arc;

        let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
        let mut definitions = Vec::new();
        let mut aliases = Vec::new();
        for i in 0..groups * count {
            let mut spelling = vec![b'A'; width];
            spelling[..15].copy_from_slice(b"urn:membership:");
            if groups > 1 {
                spelling[16..18].copy_from_slice(format!("{:02}", i / count).as_bytes());
            }
            mark(&mut spelling, i % count);
            let name = Datatype::new(String::from_utf8(spelling).unwrap());
            let alias = Datatype::new(format!("urn:alias:{i:04}"));
            definitions.push((name.clone(), Arc::clone(&boolean)));
            definitions.push((alias.clone(), Arc::new(super::R::Datatype(name))));
            aliases.push(super::R::Datatype(alias));
        }
        let definitions = super::Defs::new(definitions.into_iter().collect());
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        for probe in 0..3 {
            let s = scratch(&meter, &limits);
            let mut cache = super::DataRangeCache::new(definitions.clone(), &s).unwrap();
            for j in 0..aliases.len() {
                let i = match probe {
                    0 => j,
                    1 => aliases.len() - j - 1,
                    _ => j * 977 % aliases.len(),
                };
                let rid = cache
                    .compile_checked(&aliases[i], &s)
                    .unwrap_or_else(|err| {
                        panic!(
                            "{groups} × {count} × {width}, order {probe}, alias {j}, {} work units: {err:?}",
                            s.work.get()
                        )
                    })
                    .unwrap();
                assert!(
                    cache
                        .contains_checked(rid, &super::DVal::Bool(true), &s)
                        .unwrap()
                );
            }
            drop(cache);
            assert_eq!(meter.live(), 0);
        }
    }

    #[test]
    fn swrl_sparse_lookups_in_a_wide_group_leave_unused_tails_unread() {
        use crate::model::Datatype;
        use std::sync::Arc;

        let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
        let mut definitions = Vec::new();
        let mut probes = Vec::new();
        for i in 0..80 {
            let mut bytes = vec![b'A'; 512 << 10];
            bytes[..15].copy_from_slice(b"urn:membership:");
            bytes[64 + i] = b'C';
            let name = Datatype::new(String::from_utf8(bytes).unwrap());
            if i < 64 {
                definitions.push((name.clone(), Arc::clone(&boolean)));
            }
            if i % 16 == 0 || i >= 64 {
                let alias = Datatype::new(format!("urn:alias:{i}"));
                definitions.push((alias.clone(), Arc::new(super::R::Datatype(name))));
                probes.push((super::R::Datatype(alias), i < 64));
            }
        }
        let limits = Limits::default();
        let meter = super::Meter::new(None);
        let s = scratch(&meter, &limits);
        let mut cache =
            super::DataRangeCache::new(super::Defs::new(definitions.into_iter().collect()), &s)
                .unwrap();
        for (probe, exists) in probes.iter().rev() {
            let result = cache.compile_checked(probe, &s).unwrap();
            assert_eq!(result.is_some(), *exists);
            if let Some(rid) = result {
                assert!(
                    cache
                        .contains_checked(rid, &super::DVal::Bool(true), &s)
                        .unwrap()
                );
            }
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_colliding_long_definitions_share_one_work_budget() {
        use crate::model::Datatype;
        use std::sync::Arc;

        let width = 256 << 10;
        let mut definitions = Vec::new();
        let mut aliases = Vec::new();
        for i in 0..12u8 {
            let mut spelling = vec![b'a'; width];
            spelling[..15].copy_from_slice(b"urn:membership:");
            spelling[width - 64] = b'b' + i;
            let name = Datatype::new(String::from_utf8(spelling).unwrap());
            let alias = Datatype::new(ex(&format!("alias-{i}")));
            let literal = Literal::simple(format!("value-{i}"));
            definitions.push((
                name.clone(),
                Arc::new(super::R::OneOf(BTreeSet::from([literal.clone()]))),
            ));
            definitions.push((alias.clone(), Arc::new(super::R::Datatype(name))));
            aliases.push((super::R::Datatype(alias), literal));
        }
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = scratch(&meter, &limits);
        let mut cache =
            super::DataRangeCache::new(super::Defs::new(definitions.into_iter().collect()), &s)
                .unwrap();
        for (alias, literal) in &aliases {
            let rid = cache.compile_checked(alias, &s).unwrap().unwrap();
            let value = super::dtval::of_literal(literal).unwrap();
            assert!(cache.contains_checked(rid, &value, &s).unwrap());
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_lookup_leaves_unused_colliding_name_tails_unread() {
        use crate::model::Datatype;
        use std::sync::Arc;

        let boolean = Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN)));
        let alias = Datatype::new(ex("wanted"));
        let mut definitions = Vec::new();
        for i in 0..20 {
            let mut spelling = vec![b'a'; 1 << 20];
            spelling[..15].copy_from_slice(b"urn:membership:");
            spelling[73] = b'b' + i;
            let name = Datatype::new(String::from_utf8(spelling).unwrap());
            if i == 11 {
                definitions.push((alias.clone(), Arc::new(super::R::Datatype(name.clone()))));
            }
            definitions.push((name, Arc::clone(&boolean)));
        }
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = scratch(&meter, &limits);
        let mut cache =
            super::DataRangeCache::new(super::Defs::new(definitions.into_iter().collect()), &s)
                .unwrap();
        let rid = cache
            .compile_checked(&super::R::Datatype(alias), &s)
            .unwrap()
            .unwrap();
        assert!(
            cache
                .contains_checked(rid, &super::DVal::Bool(true), &s)
                .unwrap()
        );
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_unused_long_definitions_leave_work_for_queries() {
        use crate::model::Datatype;
        use std::sync::Arc;

        let boolean = super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN));
        let wanted = Datatype::new(ex("used"));
        let unused = "a".repeat(6 << 20);
        let defs = super::Defs::new(
            (0..3)
                .map(|i| {
                    (
                        Datatype::new(ex(&format!("{unused}{i}"))),
                        Arc::new(boolean.clone()),
                    )
                })
                .chain([(wanted.clone(), Arc::new(boolean.clone()))])
                .collect(),
        );
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = scratch(&meter, &limits);
        // Forward-chaining rounds share one Scratch, even though each builds new facts.
        for definitions in [defs.clone(), defs] {
            let mut cache = super::DataRangeCache::new(definitions, &s)
                .expect("unused definition names should leave work for the rule round");
            assert!(cache.compile_checked(&boolean, &s).unwrap().is_some());
            let rid = cache
                .compile_checked(&super::R::Datatype(wanted.clone()), &s)
                .unwrap()
                .unwrap();
            assert!(
                cache
                    .contains_checked(rid, &super::DVal::Bool(true), &s)
                    .unwrap()
            );
            drop(cache);
            assert_eq!(meter.live(), 0);
        }
    }

    fn swrl_large_rational() -> super::DVal {
        let denominator = num_bigint::BigInt::from(1) << 12_000usize;
        super::dtval::of_literal(&Literal::typed(
            format!("1/{denominator}"),
            crate::vocab::OWL_RATIONAL,
        ))
        .unwrap()
    }

    #[test]
    fn swrl_warm_unrestricted_rationals_do_not_exhaust_work() {
        use crate::model::Datatype;

        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = scratch(&meter, &limits);
        let mut cache = super::DataRangeCache::new(Default::default(), &s).unwrap();
        let value = swrl_large_rational();
        let ids = [
            crate::vocab::RDFS_LITERAL,
            crate::vocab::OWL_REAL,
            crate::vocab::OWL_RATIONAL,
        ]
        .map(|iri| {
            cache
                .compile(&super::R::Datatype(Datatype::new(iri)), &s)
                .unwrap()
                .unwrap()
        });
        let s = scratch(&meter, &limits);
        for rid in ids.into_iter().cycle().take(4) {
            assert!(cache.contains_checked(rid, &value, &s).unwrap());
        }
    }

    #[test]
    fn swrl_warm_unrestricted_rationals_need_no_scratch() {
        use crate::model::Datatype;
        use std::cell::Cell;

        let cap = Cell::new(usize::MAX);
        let admit = |bytes| bytes <= cap.get();
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let s = scratch(&meter, &limits);
        let mut cache = super::DataRangeCache::new(Default::default(), &s).unwrap();
        let value = swrl_large_rational();
        let ids = [
            crate::vocab::RDFS_LITERAL,
            crate::vocab::OWL_REAL,
            crate::vocab::OWL_RATIONAL,
        ]
        .map(|iri| {
            cache
                .compile(&super::R::Datatype(Datatype::new(iri)), &s)
                .unwrap()
                .unwrap()
        });
        let decimal = cache
            .compile(
                &super::R::Datatype(Datatype::new(format!("{}decimal", crate::vocab::XSD))),
                &s,
            )
            .unwrap()
            .unwrap();
        let baseline = meter.live();
        cap.set(baseline);
        for rid in ids {
            let (result, allocated) = super::a1_probe_alloc::measure(|| {
                cache.contains_checked(rid, &value, &scratch(&meter, &limits))
            });
            assert!(result.unwrap());
            assert_eq!(allocated.alloc_events + allocated.realloc_events, 0);
        }
        assert!(matches!(
            cache.contains_checked(decimal, &value, &scratch(&meter, &limits)),
            Err(super::WorkStop::Error(super::Error::Memory { .. }))
        ));
        assert_eq!(meter.live(), baseline);
        cap.set(usize::MAX);
        let s = scratch(&meter, &limits);
        s.work.set(super::SWRL_WORK_BUDGET - (1 << 20));
        assert!(matches!(
            cache.contains_checked(decimal, &value, &s),
            Err(super::WorkStop::Declined)
        ));
        assert_eq!(meter.live(), baseline);
        let s = scratch(&meter, &limits);
        assert!(cache.contains_checked(decimal, &value, &s).unwrap());
        let third =
            super::dtval::of_literal(&Literal::typed("1/3", crate::vocab::OWL_RATIONAL)).unwrap();
        assert!(!cache.contains_checked(decimal, &third, &s).unwrap());
        assert_eq!(meter.live(), baseline);
    }

    #[test]
    fn swrl_named_definition_retries_keep_completed_native_credit() {
        use crate::model::Datatype;
        use std::{cell::Cell, sync::Arc};

        let first = Datatype::new(ex("aChild"));
        let later = Datatype::new(ex("zChild"));
        let parent = Datatype::new(ex(&"p".repeat(256 << 10)));
        let boolean = super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN));
        let spelling = "x".repeat(32 << 10);
        let parent_range = super::R::Datatype(parent.clone());
        let defs = super::Defs::new(
            [
                (first.clone(), Arc::new(boolean)),
                (
                    later.clone(),
                    Arc::new(super::R::OneOf(BTreeSet::from([Literal::simple(
                        &spelling,
                    )]))),
                ),
                (
                    parent,
                    Arc::new(super::R::UnionOf(
                        [first.clone(), later]
                            .into_iter()
                            .map(super::R::Datatype)
                            .collect(),
                    )),
                ),
            ]
            .into_iter()
            .collect(),
        );
        let cap = Cell::new(usize::MAX);
        let admit = |bytes| bytes <= cap.get();
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let mut cache = super::DataRangeCache::new(defs, &scratch(&meter, &limits)).unwrap();
        let baseline = meter.live();
        let original_forms = cache.ranges.bytes();

        cap.set(baseline + (16 << 10));
        assert!(matches!(
            cache.compile(&parent_range, &scratch(&meter, &limits)),
            Err(super::Error::Memory { .. })
        ));
        let child_forms = cache.ranges.bytes();
        assert!(child_forms > original_forms);
        assert!(cache.memo.is_empty());
        assert_eq!(meter.live(), baseline + child_forms - original_forms);
        assert!(
            cache
                .compile(&super::R::Datatype(first), &scratch(&meter, &limits))
                .unwrap()
                .is_some()
        );
        assert_eq!(cache.ranges.bytes(), child_forms);

        let with_child_key = meter.live();
        cap.set(with_child_key + (192 << 10));
        assert!(matches!(
            cache.compile(&parent_range, &scratch(&meter, &limits)),
            Err(super::Error::Memory { .. })
        ));
        let parent_forms = cache.ranges.bytes();
        assert!(parent_forms > child_forms);
        assert_eq!(cache.memo.len(), 1);
        assert_eq!(meter.live(), with_child_key + parent_forms - child_forms);

        cap.set(usize::MAX);
        let rid = cache
            .compile(&parent_range, &scratch(&meter, &limits))
            .unwrap()
            .unwrap();
        assert_eq!(cache.ranges.bytes(), parent_forms);
        assert!(cache.ranges.contains(rid, &super::DVal::Bool(true)));
        assert!(cache.ranges.contains(rid, &super::DVal::Str(spelling)));
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_cold_boolean_meet_keeps_retained_capacity_on_later_refusal() {
        use crate::model::{Datatype, FacetRestriction, iri};

        let decimal = |number: usize| {
            let value = Literal::typed(
                format!("{number}.5"),
                &format!("{}decimal", crate::vocab::XSD),
            );
            super::R::DatatypeRestriction(
                Datatype::new(format!("{}decimal", crate::vocab::XSD)),
                ["minInclusive", "maxInclusive"]
                    .into_iter()
                    .map(|facet| FacetRestriction {
                        facet: iri(format!("{}{facet}", crate::vocab::XSD)),
                        value: value.clone(),
                    })
                    .collect(),
            )
        };
        let boolean = super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN));
        let union = super::R::UnionOf(
            std::iter::once(boolean.clone())
                .chain((0..24).map(|i| decimal(2 * i)))
                .collect(),
        );
        let name = Datatype::new(ex("booleanMeet"));
        let range = super::R::Datatype(name.clone());
        let definitions = super::Defs::new(
            [(
                name,
                std::sync::Arc::new(super::R::IntersectionOf(
                    [boolean, union].into_iter().collect(),
                )),
            )]
            .into_iter()
            .collect(),
        );
        let cap = std::cell::Cell::new(usize::MAX);
        let admit = |bytes| bytes <= cap.get();
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let mut cache = super::DataRangeCache::new(definitions, &scratch(&meter, &limits)).unwrap();
        let native_before = cache.ranges.bytes();
        let cache_before = meter.live();
        let rid = cache
            .compile(&range, &scratch(&meter, &limits))
            .unwrap()
            .unwrap();
        assert!(cache.ranges.contains(rid, &super::DVal::Bool(true)));
        let retained = cache.ranges.bytes();
        let charged = meter.live();
        assert!(charged >= cache_before + retained - native_before);

        let later = super::R::OneOf(BTreeSet::from([Literal::simple("x".repeat(1 << 20))]));
        cap.set(meter.peak());
        assert!(matches!(
            cache.compile(&later, &scratch(&meter, &limits)),
            Err(super::Error::Memory { .. })
        ));
        assert_eq!(cache.ranges.bytes(), retained);
        assert_eq!(meter.live(), charged);
        assert!(cache.ranges.contains(rid, &super::DVal::Bool(true)));

        cap.set(usize::MAX);
        assert!(
            cache
                .compile(&later, &scratch(&meter, &limits))
                .unwrap()
                .is_some()
        );
        assert_eq!(
            cache.compile(&range, &scratch(&meter, &limits)).unwrap(),
            Some(rid)
        );
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_nested_definition_lookup_stops_and_retries() {
        use crate::model::Datatype;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering::Relaxed},
        };

        let name = Datatype::new(ex("outer"));
        let next = Datatype::new(ex("next"));
        let inner = Datatype::new(ex(&"a".repeat(6 << 20)));
        let boolean = super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN));
        let long_reference = super::R::Datatype(inner.clone());
        let mut definitions = vec![
            (name.clone(), Arc::new(long_reference.clone())),
            (next.clone(), Arc::new(long_reference)),
            (inner, Arc::new(boolean)),
        ];
        for i in 0..64 {
            definitions.push((
                Datatype::new(ex(&format!("sibling-{i:02}"))),
                Arc::new(super::R::Datatype(Datatype::new(crate::vocab::XSD_BOOLEAN))),
            ));
        }
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let mut cache = super::DataRangeCache::new(
            super::Defs::new(definitions.into_iter().collect()),
            &scratch(&meter, &limits),
        )
        .unwrap();

        let outer = super::R::Datatype(name);
        let s = scratch(&meter, &limits);
        s.work.set(super::SWRL_WORK_BUDGET - (3 << 20));
        let baseline = meter.live();
        assert!(matches!(
            cache.compile_checked(&outer, &s),
            Err(super::WorkStop::Declined)
        ));
        assert!(cache.memo.is_empty());
        assert_eq!(meter.live(), baseline);

        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let cancel = Limits {
            // Stop while comparing the full name in its digest bucket.
            cancelled: Some(Arc::new(move || count.fetch_add(1, Relaxed) == 3500)),
            ..Default::default()
        };
        assert!(matches!(
            cache.compile(&outer, &scratch(&meter, &cancel)),
            Err(super::Error::Cancelled)
        ));
        assert_eq!(calls.load(Relaxed), 3501);
        assert!(cache.memo.is_empty());
        assert_eq!(meter.live(), baseline);

        let s = scratch(&meter, &limits);
        let rid = cache.compile(&outer, &s).unwrap().unwrap();
        assert!(cache.ranges.contains(rid, &super::DVal::Bool(true)));
        // Populate more entries than the original memo's first growth boundary.
        for i in 0..64 {
            let sibling = super::R::Datatype(Datatype::new(ex(&format!("sibling-{i:02}"))));
            assert!(cache.compile(&sibling, &s).unwrap().is_some());
        }
        let baseline = meter.live();
        let forms = cache.ranges.bytes();
        let s = scratch(&meter, &limits);
        s.work.set(super::SWRL_WORK_BUDGET - (3 << 20));
        let next = super::R::Datatype(next);
        assert!(matches!(
            cache.compile_checked(&next, &s),
            Err(super::WorkStop::Declined)
        ));
        assert_eq!(meter.live(), baseline);
        assert_eq!(
            cache.compile(&next, &scratch(&meter, &limits)).unwrap(),
            Some(rid)
        );
        assert_eq!(cache.ranges.bytes(), forms);
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_cold_named_decimal_meet_retries_after_exact_work_decline() {
        use crate::model::Datatype;
        use std::sync::Arc;

        let denominator = num_bigint::BigInt::from(1) << 12_000usize;
        let literals = [1, 3]
            .map(|n| Literal::typed(format!("{n}/{denominator}"), crate::vocab::OWL_RATIONAL));
        let points_name = Datatype::new(ex("rationalPoints"));
        let points = super::R::Datatype(points_name.clone());
        let name = Datatype::new(ex("decimalMeet"));
        let range = super::R::Datatype(name.clone());
        let defs = super::Defs::new(
            [
                (
                    points_name,
                    Arc::new(super::R::OneOf(BTreeSet::from(literals.clone()))),
                ),
                (
                    name,
                    Arc::new(super::R::IntersectionOf(
                        [
                            super::R::Datatype(Datatype::new(format!(
                                "{}decimal",
                                crate::vocab::XSD
                            ))),
                            points.clone(),
                        ]
                        .into_iter()
                        .collect(),
                    )),
                ),
            ]
            .into_iter()
            .collect(),
        );
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = scratch(&meter, &limits);
        let mut cache = super::DataRangeCache::new(defs, &s).unwrap();
        cache.compile(&points, &s).unwrap().unwrap();
        let baseline = meter.live();
        let forms = cache.ranges.bytes();
        let s = scratch(&meter, &limits);
        s.work.set(super::SWRL_WORK_BUDGET - (6 << 20));
        assert!(matches!(
            cache.compile_checked(&range, &s),
            Err(super::WorkStop::Declined)
        ));
        assert_eq!(cache.memo.len(), 1);
        assert_eq!(meter.live(), baseline + cache.ranges.bytes() - forms);
        let s = scratch(&meter, &limits);
        let rid = cache.compile(&range, &s).unwrap().unwrap();
        for literal in &literals {
            let value = super::dtval::of_literal(literal).unwrap();
            assert!(cache.contains_checked(rid, &value, &s).unwrap());
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_warm_exact_exception_search_admits_and_charges_comparisons() {
        let cap = std::cell::Cell::new(usize::MAX);
        let admit = |bytes| bytes <= cap.get();
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let mut cache =
            super::DataRangeCache::new(Default::default(), &scratch(&meter, &limits)).unwrap();
        let points = super::R::OneOf(
            (0..256)
                .map(|i| Literal::typed(format!("{}/3", 3 * i + 1), crate::vocab::OWL_RATIONAL))
                .collect(),
        );
        let miss =
            super::dtval::of_literal(&Literal::typed("537/5", crate::vocab::OWL_RATIONAL)).unwrap();
        for (range, expected) in [
            (points.clone(), false),
            (super::R::ComplementOf(Box::new(points)), true),
        ] {
            let rid = cache
                .compile(&range, &scratch(&meter, &limits))
                .unwrap()
                .unwrap();
            let baseline = meter.live();
            cap.set(baseline);
            let (result, allocated) = super::a1_probe_alloc::measure(|| {
                cache.contains_checked(rid, &miss, &scratch(&meter, &limits))
            });
            assert!(matches!(
                result,
                Err(super::WorkStop::Error(super::Error::Memory { .. }))
            ));
            assert_eq!(allocated.alloc_events, 0);
            assert_eq!(allocated.realloc_events, 0);
            assert_eq!(meter.live(), baseline);

            cap.set(usize::MAX);
            let s = scratch(&meter, &limits);
            s.work.set(super::SWRL_WORK_BUDGET - 1);
            assert!(matches!(
                cache.contains_checked(rid, &miss, &s),
                Err(super::WorkStop::Declined)
            ));
            assert_eq!(meter.live(), baseline);
            let s = scratch(&meter, &limits);
            assert_eq!(cache.contains_checked(rid, &miss, &s).unwrap(), expected);
            assert!((16..96).contains(&s.work.get()), "work {}", s.work.get());
            assert_eq!(meter.live(), baseline);
        }
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_cold_oversized_exact_point_declines_under_cap() {
        use crate::model::Datatype;

        let name = Datatype::new(ex("oversizedInteger"));
        let integer = Literal::typed("1".repeat(64 << 10), crate::vocab::XSD_INTEGER);
        let defs = super::Defs::new(
            [(
                name.clone(),
                std::sync::Arc::new(super::R::OneOf(BTreeSet::from([integer]))),
            )]
            .into_iter()
            .collect(),
        );
        let cap = std::cell::Cell::new(usize::MAX);
        let admit = |bytes| bytes <= cap.get();
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let mut cache = super::DataRangeCache::new(defs, &scratch(&meter, &limits)).unwrap();
        cap.set(meter.live() + (8 << 10));
        let range = super::R::Datatype(name);
        assert_eq!(
            cache.compile(&range, &scratch(&meter, &limits)).unwrap(),
            None
        );
        assert!(meter.live() <= cap.get());
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_declined_decoder_does_not_reserve_input() {
        use crate::model::{Datatype, Iri};
        let cap = 8 << 10;
        let admit = |bytes| bytes <= cap;
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits {
            max_memory: Some(cap),
            ..Limits::default()
        };
        let cache = std::cell::RefCell::new(
            super::DataRangeCache::new(Default::default(), &scratch(&meter, &limits)).unwrap(),
        );
        let baseline = meter.live();
        let dt = format!("{}integer", crate::vocab::XSD);
        let range = super::R::Datatype(Datatype::new(&dt));
        let equal = Iri::new(format!("{}equal", crate::vocab::SWRLB)).unwrap();
        let binding = super::Binding::default();
        for lit in [
            Literal::typed("1".repeat(64 << 10), &dt),
            Literal::typed(
                "1".repeat(64 << 10),
                &format!("{}dateTime", crate::vocab::XSD),
            ),
            Literal::typed("1", &format!("http://example.org/{}", "a".repeat(64 << 10))),
            Literal::typed("a".repeat(64 << 10), crate::vocab::RDF_PLAIN_LITERAL),
            Literal::simple(format!("{}\u{1}", "a".repeat(64 << 10))),
        ] {
            let s = scratch(&meter, &limits);
            let args = [lit.clone().into(), Literal::simple("short").into()];
            let (result, grant) = super::eval_builtin(&equal, &args, &binding, &s)
                .unwrap()
                .unwrap();
            assert!(matches!(result, builtins::EvalResult::Unknown));
            drop(grant);
            assert_eq!(meter.live(), baseline);
            assert_eq!(
                builtins::eval_data_range(&range, &lit, &cache, &s).unwrap(),
                None
            );
            assert_eq!(meter.live(), baseline);
        }
        let hex = Literal::typed(
            "ab".repeat(64 << 10),
            &format!("{}hexBinary", crate::vocab::XSD),
        );
        assert!(matches!(
            builtins::eval_data_range(&range, &hex, &cache, &scratch(&meter, &limits)),
            Err(super::Error::Memory { .. })
        ));
        assert_eq!(meter.live(), baseline);
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_memo_collision_and_cold_key_refusal_release_grants() {
        use crate::model::Datatype;
        use std::cell::Cell;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let cap = Cell::new(usize::MAX);
        let interrupt_copy = Cell::new(false);
        let admitted = Arc::new(AtomicBool::new(false));
        let admit = |bytes| {
            if bytes > cap.get() {
                return false;
            }
            if interrupt_copy.get() {
                admitted.store(true, Ordering::Relaxed);
            }
            true
        };
        let meter = super::Meter::new(Some(&admit));
        let limits = Limits::default();
        let mut cache =
            super::DataRangeCache::new(Default::default(), &scratch(&meter, &limits)).unwrap();
        let positive = super::R::Datatype(Datatype::new(crate::vocab::XSD_STRING));
        let negative = super::R::Datatype(Datatype::new(ex("unrecognized")));
        let digest = |range| {
            super::dtcheck::range::memo_key_checked(range, &mut |_| Ok::<_, ()>(()))
                .unwrap()
                .hash
        };
        // Install an opposite answer under each digest. Only the structural key can match.
        let s = scratch(&meter, &limits);
        cache
            .memoize(digest(&positive), &negative, None, &s)
            .unwrap_or_else(|_| panic!("could not seed negative key"));
        cache
            .memoize(digest(&negative), &positive, Some(super::Ranges::FULL), &s)
            .unwrap_or_else(|_| panic!("could not seed positive key"));
        let id = cache.compile(&positive, &s).unwrap().unwrap();
        assert_ne!(id, super::Ranges::FULL);
        assert!(cache.compile(&negative, &s).unwrap().is_none());
        let baseline = meter.live();
        for _ in 0..2 {
            assert_eq!(cache.compile(&positive, &s).unwrap(), Some(id));
            assert_eq!(cache.compile(&negative, &s).unwrap(), None);
            assert_eq!(meter.live(), baseline);
        }
        // The unknown name needs no native form. Copying its negative memo key
        // requires the spelling plus the admission already held by these entries.
        let wide = super::R::Datatype(Datatype::new(ex(&"x".repeat(64 << 10))));
        cap.set(baseline + 8192);
        assert!(matches!(
            cache.compile(&wide, &s),
            Err(super::Error::Memory { .. })
        ));
        assert!(!cache.memo.contains_key(&digest(&wide)));
        assert_eq!(meter.live(), baseline);
        cap.set(usize::MAX);
        interrupt_copy.set(true);
        let cancelled = Limits {
            cancelled: Some(Arc::new({
                let admitted = Arc::clone(&admitted);
                move || admitted.load(Ordering::Relaxed)
            })),
            ..Limits::default()
        };
        assert!(matches!(
            cache.compile(&wide, &scratch(&meter, &cancelled)),
            Err(super::Error::Cancelled)
        ));
        assert!(admitted.load(Ordering::Relaxed));
        assert!(!cache.memo.contains_key(&digest(&wide)));
        assert_eq!(meter.live(), baseline);
        interrupt_copy.set(false);
        let fresh = scratch(&meter, &limits);
        assert_eq!(cache.compile(&wide, &fresh).unwrap(), None);
        let with_key = meter.live();
        assert!(with_key > baseline);
        assert_eq!(cache.compile(&wide, &fresh).unwrap(), None);
        assert_eq!(meter.live(), with_key);
        drop(cache);
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_warm_range_membership_polls_and_releases() {
        use crate::model::Datatype;
        use std::cell::RefCell;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let chunks = 8;
        let prefix = "a".repeat(chunks * super::RANGE_POLL_STEP - 1);
        let exact = format!("{prefix}b");
        let near = format!("{prefix}c");
        let point = super::R::OneOf(BTreeSet::from([Literal::simple(&exact)]));
        let datatype = super::R::Datatype(Datatype::new(crate::vocab::XSD_STRING));
        let cancel_at = |invocation| {
            let polls = AtomicUsize::new(0);
            Limits {
                cancelled: Some(Arc::new(move || {
                    polls.fetch_add(1, Ordering::Relaxed) + 1 == invocation
                })),
                ..Limits::default()
            }
        };

        {
            let cache = RefCell::new(
                super::DataRangeCache::new(Default::default(), &scratch(&meter, &limits)).unwrap(),
            );
            cache
                .borrow_mut()
                .compile(&datatype, &scratch(&meter, &limits))
                .unwrap()
                .unwrap();
            let baseline = meter.live();
            let literal = Literal::simple(&near);
            let cancel = cancel_at(2 * chunks);
            assert!(matches!(
                builtins::eval_data_range(&datatype, &literal, &cache, &scratch(&meter, &cancel)),
                Err(super::Error::Cancelled)
            ));
            assert_eq!(meter.live(), baseline);
            assert_eq!(
                builtins::eval_data_range(&datatype, &literal, &cache, &scratch(&meter, &limits))
                    .unwrap(),
                Some(true)
            );
            assert_eq!(meter.live(), baseline);

            let rid = cache
                .borrow_mut()
                .compile(&point, &scratch(&meter, &limits))
                .unwrap()
                .unwrap();
            let baseline = meter.live();
            let cancel = cancel_at(2);
            let s = scratch(&meter, &cancel);
            let near_val = super::DVal::Str(near);
            let exact_val = super::DVal::Str(exact);
            assert!(matches!(
                super::work_result(cache.borrow().contains_checked(rid, &near_val, &s)),
                Err(super::Error::Cancelled)
            ));
            assert_eq!(meter.live(), baseline);
            let s = scratch(&meter, &limits);
            let cache_ref = cache.borrow();
            for (value, expected) in [(&near_val, false), (&exact_val, true)] {
                assert_eq!(
                    super::work_result(cache_ref.contains_checked(rid, value, &s)).unwrap(),
                    Some(expected)
                );
            }
            drop(cache_ref);
            assert_eq!(meter.live(), baseline);

            let cancel = cancel_at(2);
            assert!(matches!(
                cache
                    .borrow_mut()
                    .compile(&point, &scratch(&meter, &cancel)),
                Err(super::Error::Cancelled)
            ));
            assert_eq!(meter.live(), baseline);
            assert_eq!(
                cache
                    .borrow_mut()
                    .compile(&point, &scratch(&meter, &limits))
                    .unwrap(),
                Some(rid)
            );
            assert_eq!(meter.live(), baseline);

            let wide = super::R::IntersectionOf(
                (0..2 * super::RANGE_POLL_STEP)
                    .map(|i| super::R::Datatype(Datatype::new(ex(&format!("unsupported{i}")))))
                    .collect(),
            );
            assert!(
                cache
                    .borrow_mut()
                    .compile(&wide, &scratch(&meter, &limits))
                    .unwrap()
                    .is_none()
            );
            let baseline = meter.live();
            let cancel = cancel_at(3);
            assert!(matches!(
                cache.borrow_mut().compile(&wide, &scratch(&meter, &cancel)),
                Err(super::Error::Cancelled)
            ));
            assert_eq!(meter.live(), baseline);
            assert!(
                cache
                    .borrow_mut()
                    .compile(&wide, &scratch(&meter, &limits))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(meter.live(), baseline);
        }
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_long_contains_under_cap() {
        use crate::model::{Iri, SwrlDArg};
        const MIB: usize = 1 << 20;
        let cap = |bytes| bytes <= 4 * MIB;
        let meter = super::Meter::new(Some(&cap));
        let limits = Limits {
            max_memory: Some(4 * MIB),
            ..Limits::default()
        };
        let binding = super::Binding::default();
        let contains = Iri::new(format!("{}contains", crate::vocab::SWRLB)).unwrap();
        let haystack = SwrlDArg::Literal(Literal::simple("a".repeat(2 * MIB)));
        for (needle, expected) in [
            ("a".repeat(MIB), true),
            (format!("{}b", "a".repeat(MIB - 1)), false),
            (String::new(), true),
            ("a".repeat(2 * MIB + 1), false),
        ] {
            let s = super::Scratch {
                meter: &meter,
                limits: &limits,
                work: Default::default(),
            };
            let args = [haystack.clone(), Literal::simple(needle).into()];
            let (result, grant) = super::eval_builtin(&contains, &args, &binding, &s)
                .unwrap()
                .unwrap();
            assert!(matches!(
                (result, expected),
                (builtins::EvalResult::True, true) | (builtins::EvalResult::False, false)
            ));
            drop(grant);
            assert_eq!(meter.live(), 0);
        }
        assert!(meter.peak() < 64 << 10);
    }

    #[test]
    fn swrl_wide_intersections_poll_and_spend_during_construction() {
        use crate::model::{Datatype, DlSafeRule, SwrlAtom, SwrlVariable};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let width = 2 * super::RANGE_POLL_STEP;
        let x = SwrlVariable::new(ex("x"));
        let v = SwrlVariable::new(ex("v"));
        let source = SwrlAtom::DataPropertyAtom(
            DataProperty::new(ex("p")),
            x.clone().into(),
            v.clone().into(),
        );
        let head = SwrlAtom::ClassAtom(super::C::Class(cls("D")), x.into());
        let ranges: BTreeSet<_> = (0..width)
            .map(|i| super::R::Datatype(Datatype::new(ex(&format!("range{i}")))))
            .collect();
        let mut flat_body = vec![source.clone()];
        flat_body.extend(
            ranges
                .iter()
                .map(|range| SwrlAtom::DataRangeAtom(range.clone(), v.clone().into())),
        );
        let flat_rule = DlSafeRule::new(flat_body, vec![head.clone()]);
        let wide_rule = DlSafeRule::new(
            vec![
                source,
                SwrlAtom::DataRangeAtom(super::R::IntersectionOf(ranges.clone()), v.into()),
            ],
            vec![head],
        );
        let meter = super::Meter::new(None);
        let polls = AtomicUsize::new(0);
        let limits = Limits {
            // The body scans cross two work boundaries. Cancel inside construction.
            cancelled: Some(Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) >= 2)),
            ..Limits::default()
        };
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        assert!(matches!(
            super::rollup_rules(&[&flat_rule], None, &s),
            Err(super::Error::Cancelled)
        ));
        assert!(s.work.get() > width + 1);
        assert_eq!(meter.live(), 0);

        let limits = Limits {
            cancelled: Some(Arc::new(|| true)),
            ..Limits::default()
        };
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        {
            let mut held = super::Held::new(&meter);
            assert!(matches!(
                super::fold_unary_data_vars(&wide_rule, &mut held, &s),
                Err(super::Error::Cancelled)
            ));
        }
        assert_eq!(meter.live(), 0);
        let classes = super::C::ObjectIntersectionOf(
            (0..width)
                .map(|i| super::C::Class(cls(&format!("Class{i}"))))
                .collect(),
        );
        {
            let mut held = super::Held::new(&meter);
            held.grow(dl_reduce::ce_retained_bytes(&classes), &limits)
                .unwrap();
            assert!(matches!(
                super::work_result(super::intersect_ces(vec![classes], &mut held, &s)),
                Err(super::Error::Cancelled)
            ));
        }
        assert_eq!(meter.live(), 0);

        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: std::cell::Cell::new(super::SWRL_WORK_BUDGET - width - 32),
        };
        assert!(
            super::rollup_rules(&[&flat_rule], None, &s)
                .unwrap()
                .is_none()
        );
        assert_eq!(meter.live(), 0);

        let s = super::Scratch {
            work: Default::default(),
            ..s
        };
        let (out, held) = super::rollup_rules(&[&flat_rule], None, &s)
            .unwrap()
            .unwrap();
        assert!(matches!(
            &out[0],
            K::SubClassOf(super::C::DataSomeValuesFrom(_, super::R::IntersectionOf(actual)), _)
                if actual == &ranges
        ));
        drop((out, held));
        assert_eq!(meter.live(), 0);

        let mut held = super::Held::new(&meter);
        let out = super::fold_unary_data_vars(&wide_rule, &mut held, &s)
            .unwrap()
            .unwrap();
        assert!(matches!(
            out.as_slice(),
            [super::FoldedBodyAtom::DataExists(_, _, super::R::IntersectionOf(actual))]
                if actual == &ranges
        ));
        drop((out, held));
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_long_predicates_poll_and_preserve_unicode() {
        use crate::model::{Iri, SwrlVariable};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let meter = super::Meter::new(None);
        let binding = super::Binding::default();
        let builtin = |name: &str| Iri::new(format!("{}{name}", crate::vocab::SWRLB)).unwrap();
        let contains = builtin("contains");
        let args = [
            Literal::simple("a".repeat(8 << 20)).into(),
            Literal::simple("b").into(),
        ];
        // Cancel during XML validation and again inside the subsequent search.
        for cancel_after in [1, (8 << 20) / super::RANGE_POLL_STEP] {
            let polls = AtomicUsize::new(0);
            let limits = Limits {
                cancelled: Some(Arc::new(move || {
                    polls.fetch_add(1, Ordering::Relaxed) >= cancel_after
                })),
                ..Limits::default()
            };
            let s = super::Scratch {
                meter: &meter,
                limits: &limits,
                work: Default::default(),
            };
            assert!(matches!(
                super::eval_builtin(&contains, &args, &binding, &s),
                Err(super::Error::Cancelled)
            ));
            assert_eq!(meter.live(), 0);
        }
        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        let marks = "\u{301}".repeat(super::RANGE_POLL_STEP + 1);
        let text = format!("A{marks}Σ{marks}終 AΣ{marks}Β ΣΣ. İß 🌍");
        for (op, expected) in [
            ("lowerCase", text.to_lowercase()),
            ("upperCase", text.to_uppercase()),
        ] {
            let args = [
                SwrlVariable::new(ex("out")).into(),
                Literal::simple(text.clone()).into(),
            ];
            let (result, held) = super::eval_builtin(&builtin(op), &args, &binding, &s)
                .unwrap()
                .unwrap();
            assert!(matches!(&result, builtins::EvalResult::BindFirst(l) if l.value() == expected));
            drop((result, held));
            assert_eq!(meter.live(), 0);
        }
        for (op, pattern, expected) in [
            ("contains", format!("{marks}Β"), true),
            ("contains", format!("{marks}ΣΣ"), false),
            ("containsIgnoreCase", "i\u{307}ß".to_owned(), true),
            ("stringEqualIgnoreCase", text.to_lowercase(), true),
            ("startsWith", format!("A{marks}"), true),
            ("endsWith", "🌍".to_owned(), true),
        ] {
            let args = [
                Literal::simple(text.clone()).into(),
                Literal::simple(pattern).into(),
            ];
            let (result, held) = super::eval_builtin(&builtin(op), &args, &binding, &s)
                .unwrap()
                .unwrap();
            assert!(
                matches!(
                    (result, expected),
                    (builtins::EvalResult::True, true) | (builtins::EvalResult::False, false)
                ),
                "{op}"
            );
            drop(held);
            assert_eq!(meter.live(), 0);
        }
    }

    #[test]
    fn swrl_reverse_bindings_poll_during_preparation() {
        use crate::model::{DlSafeRule, Iri, SwrlAtom, SwrlDArg, SwrlVariable};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let concat = Iri::new(format!("{}stringConcat", crate::vocab::SWRLB)).unwrap();
        let var = |i: usize| SwrlDArg::Variable(SwrlVariable::new(ex(&format!("v{i}"))));
        let count = 2 * super::RANGE_POLL_STEP;
        let mut rule = DlSafeRule::new(
            (0..count)
                .rev()
                .map(|i| {
                    let input = if i == 0 {
                        Literal::simple("x").into()
                    } else {
                        var(i - 1)
                    };
                    SwrlAtom::BuiltInAtom(concat.clone(), vec![var(i), input])
                })
                .collect(),
            vec![],
        );
        let meter = super::Meter::new(None);
        let polls = AtomicUsize::new(0);
        // Each body atom and its input spend one unit. Poll five is in propagation.
        let cancelled = Limits {
            cancelled: Some(Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) >= 4)),
            ..Limits::default()
        };
        let s = super::Scratch {
            meter: &meter,
            limits: &cancelled,
            work: Default::default(),
        };
        assert!(matches!(
            super::rule_support(&rule, &s),
            Err(super::Error::Cancelled)
        ));
        assert_eq!(meter.live(), 0);
        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        assert!(super::rule_support(&rule, &s).unwrap().is_some());
        assert!(s.work.get() <= 8 * count);
        assert_eq!(meter.live(), 0);
        let admit = |bytes| bytes <= 1024;
        let limited = super::Meter::new(Some(&admit));
        let small = super::Scratch {
            meter: &limited,
            limits: &limits,
            work: Default::default(),
        };
        assert!(matches!(
            super::rule_support(&rule, &small),
            Err(super::Error::Memory { .. })
        ));
        assert_eq!(limited.live(), 0);
        // A cycle with no seed cannot bind any of its variables.
        *rule.body.last_mut().unwrap() =
            SwrlAtom::BuiltInAtom(concat.clone(), vec![var(0), var(count - 1)]);
        assert!(super::rule_support(&rule, &s).unwrap().is_none());
        rule.body.push(SwrlAtom::BuiltInAtom(
            concat.clone(),
            vec![var(0), Literal::simple("x").into()],
        ));
        rule.body.push(SwrlAtom::BuiltInAtom(
            concat,
            vec![var(count), var(0), var(0)],
        ));
        assert!(super::rule_support(&rule, &s).unwrap().is_some());
        rule.body.push(SwrlAtom::ClassAtom(
            super::C::Class(cls("C")),
            SwrlVariable::new(ex("v0")).into(),
        ));
        assert!(super::rule_support(&rule, &s).unwrap().is_none());
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_domain_preparation_polls_and_admits_variables() {
        use crate::model::{DlSafeRule, SwrlAtom, SwrlVariable};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let polls = AtomicUsize::new(0);
        let limits = Limits {
            cancelled: Some(Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) >= 1)),
            ..Limits::default()
        };
        let meter = super::Meter::new(None);
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        assert!(matches!(
            super::all_domains(1, 4 * super::RANGE_POLL_STEP, &s),
            Err(super::Error::Cancelled)
        ));
        assert_eq!(meter.live(), 0);
        let rule = DlSafeRule::new(
            (0..1024)
                .map(|i| {
                    SwrlAtom::ClassAtom(
                        super::C::Class(cls("C")),
                        SwrlVariable::new(ex(&format!("v{i}"))).into(),
                    )
                })
                .collect(),
            vec![],
        );
        let limits = Limits::default();
        let cap = dl_reduce::btree_set_bytes::<&str>(rule.body.len());
        let admit = |bytes| bytes <= cap;
        let limited = super::Meter::new(Some(&admit));
        let s = super::Scratch {
            meter: &limited,
            limits: &limits,
            work: Default::default(),
        };
        assert!(matches!(
            super::individual_variables(&rule, &s),
            Err(super::Error::Memory { .. })
        ));
        assert_eq!(limited.peak(), cap);
        assert_eq!(limited.live(), 0);
    }

    #[test]
    fn swrl_priority_scan_polls_and_releases_frames() {
        use crate::model::{DlSafeRule, SwrlAtom, SwrlVariable};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let polls = Arc::new(AtomicUsize::new(0));
        let counter = polls.clone();
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                counter.fetch_add(1, Ordering::Relaxed) >= 2
            })),
            ..Limits::default()
        };
        let meter = super::Meter::new(None);
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        let inds = [NamedIndividual::new(ex("a"))];
        let facts = super::Facts::build(&inds, &Saturation::new(), &[], &s)
            .unwrap()
            .unwrap();
        let var = SwrlVariable::new(ex("x"));
        let atom = SwrlAtom::ClassAtom(super::C::Class(cls("Missing")), var.into());
        let rule = DlSafeRule::new(vec![atom; 2 * super::RANGE_POLL_STEP], vec![]);
        let before = meter.live();
        s.work.set(0);
        polls.store(0, Ordering::Relaxed);
        // Two polls build the index list, the third falls inside the first priority scan.
        assert!(matches!(
            super::eval_rule_forward(
                &rule,
                &facts,
                &s,
                &mut Vec::new(),
                &mut super::Held::new(&meter),
                10
            ),
            Err(super::Error::Cancelled)
        ));
        assert_eq!(meter.live(), before);
    }

    #[test]
    fn swrl_string_chain_admission_and_release_in_both_stages() {
        use crate::model::ObjectProperty;
        use std::fmt::Write;
        let mut body = String::from(r#"BuiltInAtom(swrlb:stringConcat Variable(:v1) "ab" "ab") "#);
        for i in 2..=16 {
            let prev = i - 1;
            write!(body, "BuiltInAtom(swrlb:stringConcat Variable(:v{i}) Variable(:v{prev}) Variable(:v{prev})) ").unwrap();
        }
        // A tiny class head keeps the final assertion charge independent of the
        // 128 KiB intermediate. A refusal must come from evaluation itself.
        let doc = ofn_read::parse(&format!(
            r#"
            Prefix(:=<http://ex.org/>)
            Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)
            Prefix(swrlb:=<http://www.w3.org/2003/11/swrlb#>)
            Ontology(DLSafeRule(Body({body}
                BuiltInAtom(swrlb:stringLength "131072"^^xsd:integer Variable(:v16)))
                Head(ClassAtom(:Hit :a))))"#
        ))
        .unwrap();
        let K::DlSafeRule(rule) = &doc.axioms[0].kind else {
            panic!()
        };
        assert!(rule.is_dl_safe());
        let inds = [NamedIndividual::new(ex("a"))];
        let aux = ObjectProperty::new(ex("aux"));
        let limits = Limits::default();
        let fact_meter = super::Meter::new(None);
        let fact_s = super::Scratch {
            meter: &fact_meter,
            limits: &limits,
            work: Default::default(),
        };
        let facts = super::Facts::build(&inds, &Saturation::new(), &[], &fact_s)
            .unwrap()
            .unwrap();
        for forward in [true, false] {
            for cap in [32 << 10, 2 << 20] {
                let admit = |bytes| bytes <= cap;
                let meter = super::Meter::new(Some(&admit));
                let s = super::Scratch {
                    meter: &meter,
                    limits: &limits,
                    work: Default::default(),
                };
                let result = if forward {
                    let mut out = Vec::new();
                    let mut held = super::Held::new(&meter);
                    super::eval_rule_forward(rule, &facts, &s, &mut out, &mut held, 10)
                        .map(|ok| ok.then_some((out, held)))
                } else {
                    super::ground_rules_exact(&[rule], &facts, &aux, &s)
                };
                if cap < 131_072 {
                    assert!(matches!(result, Err(super::Error::Memory { .. })));
                    drop(result);
                } else {
                    let (out, held) = result.unwrap().expect("complete evaluation");
                    assert_eq!(
                        out,
                        [K::ClassAssertion(
                            super::C::Class(cls("Hit")),
                            super::Individual::Named(inds[0].clone())
                        )]
                    );
                    assert!(meter.peak() >= 2 * 131_072 - 4);
                    assert_eq!(meter.live(), held.bytes);
                    drop((out, held));
                }
                assert_eq!(meter.live(), 0);
            }
        }
    }

    #[test]
    fn swrl_backtracking_rebinds_generated_data_heads() {
        use crate::model::{Individual, ObjectProperty};
        let doc = ofn_read::parse(
            r#"
            Prefix(:=<http://ex.org/>)
            Prefix(swrlb:=<http://www.w3.org/2003/11/swrlb#>)
            Ontology(
                FunctionalDataProperty(:source)
                DataPropertyAssertion(:source :a "  one ")
                DataPropertyAssertion(:source :b "two  ")
                DLSafeRule(Body(
                    BuiltInAtom(swrlb:stringConcat Variable(:z) Variable(:y) "!")
                    DataPropertyAtom(:source Variable(:x) Variable(:v))
                    BuiltInAtom(swrlb:normalizeSpace Variable(:y) Variable(:v)))
                    Head(DataPropertyAtom(:target Variable(:x) Variable(:z))))
            )"#,
        )
        .unwrap();
        let kinds: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let rule = kinds
            .iter()
            .find_map(|k| match k {
                K::DlSafeRule(rule) => Some(rule),
                _ => None,
            })
            .unwrap();
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        let inds = [NamedIndividual::new(ex("a")), NamedIndividual::new(ex("b"))];
        let facts = super::Facts::build(&inds, &Saturation::new(), &kinds, &s)
            .unwrap()
            .unwrap();
        let before = meter.live();
        let expected = [("a", "one!"), ("b", "two!")].map(|(i, v)| {
            K::DataPropertyAssertion(
                DataProperty::new(ex("target")),
                Individual::Named(NamedIndividual::new(ex(i))),
                Literal::simple(v),
            )
        });
        let mut held = super::Held::new(&meter);
        let mut out = Vec::new();
        assert!(super::eval_rule_forward(rule, &facts, &s, &mut out, &mut held, 10).unwrap());
        out.sort();
        assert_eq!(out, expected);
        drop((out, held));
        assert_eq!(meter.live(), before);

        let aux = ObjectProperty::new(ex("aux"));
        let (mut out, held) = super::ground_rules_exact(&[rule], &facts, &aux, &s)
            .unwrap()
            .unwrap();
        out.sort();
        assert_eq!(out, expected);
        drop((out, held));
        assert_eq!(meter.live(), before);
    }

    #[test]
    fn swrl_string_buffers_keep_capacity_and_poll() {
        use crate::model::{Iri, SwrlDArg, SwrlVariable};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: Default::default(),
        };
        let binding = super::Binding::default();
        let out = SwrlDArg::Variable(SwrlVariable::new(ex("out")));
        let text = format!("   β{}🌍  ", " \t".repeat(4096));
        let input = SwrlDArg::Literal(Literal::simple(text.clone()));
        let normalize = Iri::new(format!("{}normalizeSpace", crate::vocab::SWRLB)).unwrap();
        let args = [out.clone(), input];
        let (result, held) = super::eval_builtin(&normalize, &args, &binding, &s)
            .unwrap()
            .unwrap();
        let builtins::EvalResult::BindFirst(lit) = result else {
            panic!()
        };
        assert_eq!(lit.value(), "β 🌍");
        assert!(meter.live() >= text.len());
        drop((lit, held));
        assert_eq!(meter.live(), 0);
        let substring = Iri::new(format!("{}substring", crate::vocab::SWRLB)).unwrap();
        let args = [
            out,
            Literal::simple("λ🌍終").into(),
            Literal::typed("2", crate::vocab::XSD_INTEGER).into(),
            Literal::typed("1", crate::vocab::XSD_INTEGER).into(),
        ];
        let (result, held) = super::eval_builtin(&substring, &args, &binding, &s)
            .unwrap()
            .unwrap();
        assert!(matches!(&result, builtins::EvalResult::BindFirst(lit) if lit.value() == "🌍"));
        drop((result, held));
        assert_eq!(meter.live(), 0);

        let polls = AtomicUsize::new(0);
        let cancelled = Limits {
            cancelled: Some(Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) >= 3)),
            ..Limits::default()
        };
        let s = super::Scratch {
            limits: &cancelled,
            ..s
        };
        let args = [args[0].clone(), Literal::simple(text).into()];
        assert!(matches!(
            super::eval_builtin(&normalize, &args, &binding, &s),
            Err(super::Error::Cancelled)
        ));
        assert_eq!(meter.live(), 0);
    }

    #[test]
    fn swrl_rollup_and_domains_obey_the_memory_meter() {
        let doc = ofn_read::parse(
            "Prefix(:=<urn:test:>) Ontology(
                DLSafeRule(
                    Body(ClassAtom(:A Variable(:x)) ClassAtom(:B Variable(:y))
                         ObjectPropertyAtom(:p Variable(:x) Variable(:y)))
                    Head(ClassAtom(:C Variable(:x)) ClassAtom(:D Variable(:y)))
                )
            )",
        )
        .unwrap();
        let K::DlSafeRule(rule) = &doc.axioms[0].kind else {
            panic!("expected a rule");
        };
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: std::cell::Cell::new(0),
        };
        let (axioms, held) = super::rollup_rules(&[rule], None, &s).unwrap().unwrap();
        assert_eq!(axioms.len(), 2);
        assert_eq!(
            meter.live(),
            super::vec_bytes(&axioms)
                + axioms
                    .iter()
                    .map(dl_reduce::axiom_retained_heap_bytes)
                    .sum::<usize>()
        );
        drop((axioms, held));
        assert_eq!(meter.live(), 0);

        let cap = meter.peak() / 2;
        let admit = |bytes| bytes <= cap;
        let limited = super::Meter::new(Some(&admit));
        let s = super::Scratch {
            meter: &limited,
            ..s
        };
        assert!(matches!(
            super::rollup_rules(&[rule], None, &s),
            Err(super::Error::Memory { .. })
        ));
        assert!(matches!(
            super::all_domains(32, cap, &s),
            Err(super::Error::Memory { .. })
        ));
        assert_eq!(limited.live(), 0);
    }

    #[test]
    fn swrl_class_and_object_property_atoms_derive_types_and_relations() {
        let body = r#"
            Declaration(Class(:Person))
            Declaration(Class(:Parent))
            Declaration(Class(:Uncle))
            Declaration(Class(:Male))
            Declaration(ObjectProperty(:hasParent))
            Declaration(ObjectProperty(:hasBrother))
            Declaration(ObjectProperty(:hasUncle))
            Declaration(NamedIndividual(:alice))
            Declaration(NamedIndividual(:bob))
            Declaration(NamedIndividual(:carl))
            ObjectPropertyRange(:hasUncle :Uncle)
            ObjectPropertyAssertion(:hasParent :alice :bob)
            ObjectPropertyAssertion(:hasBrother :bob :carl)
            ClassAssertion(:Male :carl)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:hasParent Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:hasBrother Variable(:y) Variable(:z))
                    ClassAtom(:Male Variable(:z))
                )
                Head(
                    ObjectPropertyAtom(:hasUncle Variable(:x) Variable(:z))
                )
            )
            EquivalentClasses(:HasUncle ObjectSomeValuesFrom(:hasUncle :Uncle))
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(ind_types(&sat, "carl").contains(&ex("Uncle")));
        assert!(ind_types(&sat, "alice").contains(&ex("HasUncle")));
    }

    #[test]
    fn swrl_dl_safe_ignores_unnamed_existential_witness() {
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:B))
            Declaration(Class(:C))
            Declaration(Class(:HasRC))
            Declaration(ObjectProperty(:r))
            Declaration(NamedIndividual(:i))
            Declaration(NamedIndividual(:b))
            SubClassOf(:A ObjectSomeValuesFrom(:r :B))
            EquivalentClasses(:HasRC ObjectSomeValuesFrom(:r :C))
            ClassAssertion(:A :i)
            ClassAssertion(:B :b)
            DLSafeRule(
                Body(ClassAtom(:B Variable(:x)))
                Head(ClassAtom(:C Variable(:x)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete);
        assert_eq!(c.consistency, Consistency::Consistent);
        // Named individual :b triggers the DL-safe rule.
        assert!(ind_types(&sat, "b").contains(&ex("C")));
        // The unnamed existential witness of :r for :i MUST NOT trigger the DL-safe rule.
        assert!(!c.taxonomy.is_subclass(&cls("B"), &cls("C")));
        assert!(!ind_types(&sat, "i").contains(&ex("HasRC")));
    }

    #[test]
    fn swrl_vacuous_without_named_individuals() {
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:B))
            DLSafeRule(
                Body(ClassAtom(:A Variable(:x)))
                Head(ClassAtom(:B Variable(:x)))
            )
        "#;
        let (c, _sat) = run_ofn(body, Limits::default());
        assert!(c.complete);
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(!c.taxonomy.is_subclass(&cls("A"), &cls("B")));
    }

    #[test]
    fn swrl_same_and_different_individuals_atoms() {
        let body = r#"
            Declaration(Class(:P))
            Declaration(Class(:Q))
            Declaration(Class(:Marked))
            Declaration(ObjectProperty(:rel))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            ClassAssertion(:P :a)
            ClassAssertion(:Q :c)
            DisjointClasses(:P :Q)
            ObjectPropertyAssertion(:rel :a :b)
            DLSafeRule(
                Body(ObjectPropertyAtom(:rel Variable(:x) Variable(:y)))
                Head(SameIndividualAtom(Variable(:x) Variable(:y)))
            )
            DLSafeRule(
                Body(
                    SameIndividualAtom(Variable(:x) :a)
                    DifferentIndividualsAtom(Variable(:x) Variable(:z))
                )
                Head(ClassAtom(:Marked Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete);
        assert_eq!(c.consistency, Consistency::Consistent);
        // :b merged with :a inherits :P, and :c (disjoint from :P hence different from :a) gets :Marked.
        assert!(ind_types(&sat, "b").contains(&ex("P")));
        assert!(ind_types(&sat, "c").contains(&ex("Marked")));
    }

    #[test]
    fn swrl_data_property_data_range_and_builtins() {
        let body = r#"
            Declaration(Class(:Adult))
            Declaration(Class(:HighScore))
            Declaration(Class(:Tagged))
            Declaration(DataProperty(:age))
            Declaration(DataProperty(:score))
            Declaration(DataProperty(:bonus))
            Declaration(DataProperty(:first))
            Declaration(DataProperty(:last))
            Declaration(DataProperty(:full))
            FunctionalDataProperty(:score)
            FunctionalDataProperty(:bonus)
            FunctionalDataProperty(:first)
            FunctionalDataProperty(:last)
            Declaration(NamedIndividual(:alice))
            Declaration(NamedIndividual(:bob))
            DataPropertyAssertion(:age :alice "25"^^xsd:integer)
            DataPropertyAssertion(:age :bob "12"^^xsd:integer)
            DataPropertyAssertion(:score :alice "70"^^xsd:integer)
            DataPropertyAssertion(:bonus :alice "40"^^xsd:integer)
            DataPropertyAssertion(:score :bob "30"^^xsd:integer)
            DataPropertyAssertion(:bonus :bob "20"^^xsd:integer)
            DataPropertyAssertion(:first :alice "Ada"^^xsd:string)
            DataPropertyAssertion(:last :alice "Lovelace"^^xsd:string)
            DataPropertyAssertion(:first :bob "Bob"^^xsd:string)
            DataPropertyAssertion(:last :bob "Smith"^^xsd:string)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:age Variable(:x) Variable(:a))
                    DataRangeAtom(
                        DatatypeRestriction(xsd:integer xsd:minInclusive "18"^^xsd:integer)
                        Variable(:a)
                    )
                )
                Head(ClassAtom(:Adult Variable(:x)))
            )
            DLSafeRule(
                Body(
                    DataPropertyAtom(:score Variable(:x) Variable(:s))
                    DataPropertyAtom(:bonus Variable(:x) Variable(:b))
                    BuiltInAtom(swrlb:add Variable(:t) Variable(:s) Variable(:b))
                    BuiltInAtom(swrlb:greaterThan Variable(:t) "100"^^xsd:integer)
                )
                Head(ClassAtom(:HighScore Variable(:x)))
            )
            DLSafeRule(
                Body(
                    DataPropertyAtom(:first Variable(:x) Variable(:f))
                    DataPropertyAtom(:last Variable(:x) Variable(:l))
                    BuiltInAtom(swrlb:stringConcat Variable(:out) Variable(:f) " "^^xsd:string Variable(:l))
                )
                Head(DataPropertyAtom(:full Variable(:x) Variable(:out)))
            )
            EquivalentClasses(:Tagged DataHasValue(:full "Ada Lovelace"^^xsd:string))
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete);
        assert_eq!(c.consistency, Consistency::Consistent);
        let alice = ind_types(&sat, "alice");
        let bob = ind_types(&sat, "bob");
        assert!(alice.contains(&ex("Adult")));
        assert!(alice.contains(&ex("HighScore")));
        assert!(alice.contains(&ex("Tagged")));
        assert!(!bob.contains(&ex("Adult")));
        assert!(!bob.contains(&ex("HighScore")));
        assert!(!bob.contains(&ex("Tagged")));
    }

    #[test]
    fn swrl_disjunctive_reasoning_and_contraposition() {
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:B))
            Declaration(Class(:C))
            Declaration(Class(:D))
            Declaration(NamedIndividual(:i))
            Declaration(NamedIndividual(:j))
            ClassAssertion(ObjectUnionOf(:A :B) :i)
            ClassAssertion(ObjectUnionOf(:A :B) :j)
            ClassAssertion(ObjectComplementOf(:D) :j)
            DLSafeRule(
                Body(ClassAtom(:A Variable(:x)))
                Head(ClassAtom(:C Variable(:x)))
            )
            DLSafeRule(
                Body(ClassAtom(:B Variable(:x)))
                Head(ClassAtom(:C Variable(:x)))
            )
            DLSafeRule(
                Body(ClassAtom(:A Variable(:x)))
                Head(ClassAtom(:D Variable(:x)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete);
        assert_eq!(c.consistency, Consistency::Consistent);
        // Case analysis over ObjectUnionOf(:A :B) derives :C(:i).
        assert!(ind_types(&sat, "i").contains(&ex("C")));
        // Contraposition from not :D(:j) and :A(?x) -> :D(?x) eliminates :A(:j), proving :B(:j).
        assert!(ind_types(&sat, "j").contains(&ex("B")));
        assert!(ind_types(&sat, "j").contains(&ex("C")));
    }

    #[test]
    fn swrl_nominal_class_unsatisfiability() {
        let body = r#"
            Declaration(Class(:Flag))
            Declaration(Class(:Bad))
            Declaration(Class(:Special))
            Declaration(NamedIndividual(:i))
            EquivalentClasses(:Special ObjectIntersectionOf(ObjectOneOf(:i) :Flag))
            DisjointClasses(:Flag :Bad)
            DLSafeRule(
                Body(ClassAtom(:Special Variable(:x)))
                Head(ClassAtom(:Bad Variable(:x)))
            )
        "#;
        let (c, _sat) = run_ofn(body, Limits::default());
        assert!(c.complete);
        assert_eq!(c.consistency, Consistency::Consistent);
        let unsat: Vec<Class> = c.taxonomy.unsatisfiable().cloned().collect();
        assert!(
            unsat.contains(&cls("Special")),
            "expected :Special to be unsatisfiable, got {unsat:?}"
        );
    }

    #[test]
    fn swrl_inconsistency_via_card_zero_and_disjoint_different_individuals() {
        let body = r#"
            Declaration(Class(:HospDept))
            Declaration(Class(:OutClinic))
            Declaration(ObjectProperty(:hasRel))
            Declaration(ObjectProperty(:hasReq))
            Declaration(ObjectProperty(:hasPat))
            Declaration(ObjectProperty(:dept))
            Declaration(ObjectProperty(:clinic))
            Declaration(NamedIndividual(:sit))
            Declaration(NamedIndividual(:req))
            Declaration(NamedIndividual(:pat))
            Declaration(NamedIndividual(:d1))
            Declaration(NamedIndividual(:c1))
            Declaration(NamedIndividual(:rel1))
            DisjointClasses(:HospDept :OutClinic)
            ClassAssertion(ObjectExactCardinality(0 :hasRel) :sit)
            ObjectPropertyAssertion(:hasReq :sit :req)
            ObjectPropertyAssertion(:hasPat :sit :pat)
            ObjectPropertyAssertion(:dept :req :d1)
            ObjectPropertyAssertion(:clinic :pat :c1)
            ClassAssertion(:HospDept :d1)
            ClassAssertion(:OutClinic :c1)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:hasReq Variable(:s) Variable(:r))
                    ObjectPropertyAtom(:hasPat Variable(:s) Variable(:p))
                    ObjectPropertyAtom(:dept Variable(:r) Variable(:d))
                    ObjectPropertyAtom(:clinic Variable(:p) Variable(:c))
                    DifferentIndividualsAtom(Variable(:d) Variable(:c))
                )
                Head(
                    ObjectPropertyAtom(:hasRel Variable(:s) :rel1)
                )
            )
        "#;
        let (c, _sat) = run_ofn(body, Limits::default());
        assert!(c.complete);
        assert_eq!(c.consistency, Consistency::Inconsistent);
    }

    #[test]
    fn swrl_inconsistent_lower_bound_certifies_beside_unsupported_builtin() {
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:B))
            Declaration(NamedIndividual(:i))
            DisjointClasses(:A :B)
            ClassAssertion(:A :i)
            DLSafeRule(
                Body(ClassAtom(:A Variable(:x)))
                Head(ClassAtom(:B Variable(:x)))
            )
            DLSafeRule(
                Body(
                    ClassAtom(:A Variable(:x))
                    BuiltInAtom(<http://swrl.stanford.edu/ontologies/built-ins/3.3/abox.owl#hasClass> Variable(:x) Variable(:y))
                )
                Head(ClassAtom(:B Variable(:x)))
            )
        "#;
        let (c, _sat) = run_ofn(body, Limits::default());
        assert!(c.complete);
        assert_eq!(c.consistency, Consistency::Inconsistent);
    }

    #[test]
    fn swrl_unsupported_builtin_declines_cleanly_when_consistent() {
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:B))
            Declaration(NamedIndividual(:i))
            ClassAssertion(:A :i)
            DLSafeRule(
                Body(
                    ClassAtom(:A Variable(:x))
                    BuiltInAtom(<http://ex.org/custom#mystery> Variable(:x))
                )
                Head(ClassAtom(:B Variable(:x)))
            )
        "#;
        let (c, excluded) = run_ofn_ex(body, Limits::default());
        assert!(!c.complete, "must decline cleanly on unsupported built-in");
        assert_eq!(c.consistency, Consistency::Unknown);
        assert!(
            excluded
                .iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should record the unsupported rule: {excluded:?}"
        );
    }

    #[test]
    fn swrl_non_dl_safe_rule_declines_cleanly() {
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:B))
            Declaration(NamedIndividual(:i))
            ClassAssertion(:A :i)
            DLSafeRule(
                Body(ClassAtom(:A Variable(:x)))
                Head(ClassAtom(:B Variable(:y)))
            )
        "#;
        let (c, excluded) = run_ofn_ex(body, Limits::default());
        assert!(!c.complete, "must decline cleanly on non-DL-safe rule");
        assert_eq!(c.consistency, Consistency::Unknown);
        assert!(
            excluded
                .iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should record the non-DL-safe rule: {excluded:?}"
        );
    }

    #[test]
    fn swrl_rollup_cyclic_rules_and_four_arm_determinism() {
        // Mirrors the cyclic Singleton/SingletonMethod/SingletonField rule structure of ore_ont_2526.
        let body = r#"
            Declaration(Class(:Class))
            Declaration(Class(:Method))
            Declaration(Class(:Field))
            Declaration(Class(:Singleton))
            Declaration(Class(:SingletonMethod))
            Declaration(Class(:SingletonField))
            Declaration(ObjectProperty(:hasMethod))
            Declaration(ObjectProperty(:hasField))
            Declaration(ObjectProperty(:returns))
            Declaration(ObjectProperty(:hasType))
            Declaration(NamedIndividual(:c1))
            Declaration(NamedIndividual(:m1))
            Declaration(NamedIndividual(:f1))
            SubClassOf(:Singleton :Class)
            SubClassOf(:SingletonMethod :Method)
            SubClassOf(:SingletonField :Field)
            ClassAssertion(:Class :c1)
            ClassAssertion(:Method :m1)
            ClassAssertion(:Field :f1)
            ObjectPropertyAssertion(:hasMethod :c1 :m1)
            ObjectPropertyAssertion(:hasField :c1 :f1)
            ObjectPropertyAssertion(:returns :m1 :c1)
            ObjectPropertyAssertion(:hasType :f1 :c1)
            DLSafeRule(
                Body(
                    ClassAtom(:Class Variable(:c))
                    ObjectPropertyAtom(:hasMethod Variable(:c) Variable(:m))
                    ObjectPropertyAtom(:hasField Variable(:c) Variable(:f))
                    ObjectPropertyAtom(:returns Variable(:m) Variable(:c))
                    ObjectPropertyAtom(:hasType Variable(:f) Variable(:c))
                )
                Head(
                    ClassAtom(:Singleton Variable(:c))
                    ClassAtom(:SingletonMethod Variable(:m))
                    ClassAtom(:SingletonField Variable(:f))
                )
            )
        "#;
        type Snapshot = (Consistency, Vec<(Class, Class)>, Vec<BTreeSet<String>>);
        let mut baseline: Option<Snapshot> = None;
        for threads in [1usize, 4] {
            for expansion in [Expansion::Cautious, Expansion::Eager] {
                let limits = Limits {
                    threads,
                    expansion,
                    ..Default::default()
                };
                let (c, sat) = run_ofn(body, limits);
                assert!(c.complete);
                assert_eq!(c.consistency, Consistency::Consistent);
                assert!(ind_types(&sat, "c1").contains(&ex("Singleton")));
                assert!(ind_types(&sat, "m1").contains(&ex("SingletonMethod")));
                assert!(ind_types(&sat, "f1").contains(&ex("SingletonField")));
                let mut edges: Vec<(Class, Class)> = Vec::new();
                for cls_item in c.taxonomy.classes() {
                    for &p in c.taxonomy.parents(cls_item) {
                        for sup in &c.taxonomy.nodes()[p].classes {
                            edges.push((cls_item.clone(), sup.clone()));
                        }
                    }
                }
                edges.sort();
                let real = vec![
                    ind_types(&sat, "c1"),
                    ind_types(&sat, "m1"),
                    ind_types(&sat, "f1"),
                ];
                let snap = (c.consistency, edges, real);
                if let Some(ref base) = baseline {
                    assert_eq!(
                        base, &snap,
                        "mismatch for threads={threads} expansion={expansion:?}"
                    );
                } else {
                    baseline = Some(snap);
                }
            }
        }
        // Keep NamedIndividual import used for type check clarity.
        let _ = NamedIndividual::new(ex("c1"));
    }

    #[test]
    fn swrl_inconsistent_partial_lower_bound_certifies_complete() {
        // Mirrors ore_ont_10860: an ontology whose OWL subset alone is partial (e.g. an
        // unsupported counting/disjunctive axiom plus an unsupported Stanford built-in rule)
        // still certifies complete inconsistency when a sound DL-safe SWRL rule derives a
        // contradiction in the lower bound.
        let body = r#"
            Declaration(Class(:HospDept))
            Declaration(Class(:OutClinic))
            Declaration(Class(:U1))
            Declaration(Class(:U2))
            Declaration(ObjectProperty(:hasRel))
            Declaration(ObjectProperty(:hasReq))
            Declaration(ObjectProperty(:hasPat))
            Declaration(ObjectProperty(:dept))
            Declaration(ObjectProperty(:clinic))
            Declaration(NamedIndividual(:sit))
            Declaration(NamedIndividual(:req))
            Declaration(NamedIndividual(:pat))
            Declaration(NamedIndividual(:d1))
            Declaration(NamedIndividual(:c1))
            Declaration(NamedIndividual(:rel1))
            DisjointClasses(:HospDept :OutClinic)
            ClassAssertion(ObjectExactCardinality(0 :hasRel) :sit)
            ObjectPropertyAssertion(:hasReq :sit :req)
            ObjectPropertyAssertion(:hasPat :sit :pat)
            ObjectPropertyAssertion(:dept :req :d1)
            ObjectPropertyAssertion(:clinic :pat :c1)
            ClassAssertion(:HospDept :d1)
            ClassAssertion(:OutClinic :c1)
            SubClassOf(:U1 ObjectUnionOf(:U2 ObjectMinCardinality(3 :hasReq :HospDept)))
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:hasReq Variable(:s) Variable(:r))
                    ObjectPropertyAtom(:hasPat Variable(:s) Variable(:p))
                    ObjectPropertyAtom(:dept Variable(:r) Variable(:d))
                    ObjectPropertyAtom(:clinic Variable(:p) Variable(:c))
                    DifferentIndividualsAtom(Variable(:d) Variable(:c))
                )
                Head(
                    ObjectPropertyAtom(:hasRel Variable(:s) :rel1)
                )
            )
            DLSafeRule(
                Body(
                    ClassAtom(:HospDept Variable(:x))
                    BuiltInAtom(<http://swrl.stanford.edu/ontologies/built-ins/3.3/abox.owl#hasClass> Variable(:x) Variable(:y))
                )
                Head(ClassAtom(:OutClinic Variable(:x)))
            )
        "#;
        // Force Tier D budget to 1 so the OWL lower bound falls back to partial Horn,
        // proving monotonicity still certifies complete inconsistency via Stage 3.
        let limits = Limits {
            dl_work: Some(1),
            ..Default::default()
        };
        let (c, excluded) = run_ofn_ex(body, limits);
        assert!(c.complete, "inconsistent lower bound must certify complete");
        assert_eq!(c.consistency, Consistency::Inconsistent);
        assert!(
            excluded.is_empty(),
            "expected no excluded axioms: {excluded:?}"
        );
    }

    #[test]
    fn swrl_p0_decimal_add_exact_precision() {
        let body = r#"
            Declaration(Class(:Item))
            Declaration(DataProperty(:val))
            FunctionalDataProperty(:val)
            Declaration(NamedIndividual(:p))
            ClassAssertion(:Item :p)
            DataPropertyAssertion(:val :p "0.3"^^xsd:decimal)
            DLSafeRule(
                Body(
                    ClassAtom(:Item Variable(:x))
                    BuiltInAtom(swrlb:add Variable(:z) "0.1"^^xsd:decimal "0.2"^^xsd:decimal)
                )
                Head(DataPropertyAtom(:val Variable(:x) Variable(:z)))
            )
        "#;
        let (c, _sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
    }

    #[test]
    fn swrl_p0_double_add_preserves_double_range() {
        let body = r#"
            Declaration(DataProperty(:v))
            Declaration(DataProperty(:w))
            FunctionalDataProperty(:v)
            DataPropertyRange(:w xsd:double)
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:v :p "2.0e0"^^xsd:double)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:v Variable(:x) Variable(:v))
                    BuiltInAtom(swrlb:add Variable(:z) Variable(:v) "1.0e0"^^xsd:double)
                )
                Head(DataPropertyAtom(:w Variable(:x) Variable(:z)))
            )
        "#;
        let (c, _sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
    }

    #[test]
    fn swrl_p0_data_range_integer_excludes_double() {
        let body = r#"
            Declaration(DataProperty(:v))
            FunctionalDataProperty(:v)
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:v :p "5.0"^^xsd:double)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:v Variable(:x) Variable(:v))
                    DataRangeAtom(xsd:integer Variable(:v))
                )
                Head(ClassAtom(owl:Nothing :p))
            )
        "#;
        let (c, _sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
    }

    #[test]
    fn swrl_p0_literal_match_disjoint_integer_and_double() {
        let body = r#"
            Declaration(DataProperty(:w))
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:w :p "1.0"^^xsd:double)
            DLSafeRule(
                Body(DataPropertyAtom(:w Variable(:x) "1"^^xsd:integer))
                Head(ClassAtom(owl:Nothing :p))
            )
        "#;
        let (c, _sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
    }

    #[test]
    fn swrl_orders_literals_with_the_same_language_tag() {
        for (op, constant) in [
            ("lessThanOrEqual", r#""a"@EN"#),
            ("lessThan", r#""b"@en"#),
            ("greaterThanOrEqual", r#""a"@en"#),
        ] {
            let body = format!(
                r#"DataPropertyAssertion(:p :a "a"@en)
                   DLSafeRule(
                       Body(DataPropertyAtom(:p Variable(:x) Variable(:v))
                            BuiltInAtom(swrlb:{op} Variable(:v) {constant}))
                       Head()
                   )"#
            );
            let (c, _) = run_ofn(&body, Limits::default());
            assert!(!c.consistent && c.complete, "{op} {constant}");
            assert_eq!(c.consistency, Consistency::Inconsistent);
        }
    }

    #[test]
    fn swrl_declines_ordering_incomparable_language_tags() {
        for constant in [r#""a"@fr"#, r#""b""#] {
            let body = format!(
                r#"FunctionalDataProperty(:p)
                   DataPropertyAssertion(:p :a "a"@en)
                   DLSafeRule(
                       Body(DataPropertyAtom(:p Variable(:x) Variable(:v))
                            BuiltInAtom(swrlb:lessThanOrEqual Variable(:v) {constant}))
                       Head()
                   )"#
            );
            let (c, _) = run_ofn(&body, Limits::default());
            assert!(!c.complete, "{constant}");
            assert_eq!(c.consistency, Consistency::Unknown);
        }
    }

    #[test]
    fn swrl_not_equal_includes_values_outside_the_constant_datatype() {
        for assertion in [
            r#"DataPropertyAssertion(:p :a "5"^^xsd:integer)"#,
            "ClassAssertion(DataSomeValuesFrom(:p xsd:integer) :a)",
        ] {
            for constant in [r#""green""#, r#""true"^^xsd:boolean"#] {
                let body = format!(
                    r#"{assertion}
                       DLSafeRule(
                           Body(DataPropertyAtom(:p Variable(:x) Variable(:d))
                                BuiltInAtom(swrlb:notEqual Variable(:d) {constant}))
                           Head()
                       )"#
                );
                let (c, _) = run_ofn(&body, Limits::default());
                assert!(!c.consistent && c.complete, "{assertion} {constant}");
                assert_eq!(c.consistency, Consistency::Inconsistent);
            }
        }
    }

    #[test]
    fn swrl_p1_unary_numeric_builtin_does_not_miss_double_entailment() {
        let body = r#"
            Declaration(Class(:Hit))
            Declaration(DataProperty(:v))
            Declaration(NamedIndividual(:p))
            ClassAssertion(
                DataSomeValuesFrom(:v DatatypeRestriction(xsd:double xsd:minExclusive "10.0"^^xsd:double))
                :p
            )
            DLSafeRule(
                Body(
                    DataPropertyAtom(:v Variable(:x) Variable(:val))
                    BuiltInAtom(swrlb:greaterThan Variable(:val) "5"^^xsd:integer)
                )
                Head(ClassAtom(:Hit Variable(:x)))
            )
        "#;
        let (c, excluded) = run_ofn_ex(body, Limits::default());
        assert!(
            !c.complete,
            "must not claim complete without double entailment; got {c:?}"
        );
        assert_eq!(c.consistency, Consistency::Unknown);
        assert!(
            excluded
                .iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should record the declined rule: {excluded:?}"
        );
    }

    #[test]
    fn swrl_p1_stage4_unknown_builtin_declines_cleanly() {
        // Non-terminating decimal division (1 / 3) must yield EvalResult::Unknown so Stage 4
        // declines cleanly rather than dropping the ground clause and claiming complete: true.
        let non_terminating = r#"
            Declaration(Class(:Hit))
            Declaration(DataProperty(:a))
            Declaration(DataProperty(:b))
            FunctionalDataProperty(:a)
            FunctionalDataProperty(:b)
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:a :p "1"^^xsd:decimal)
            DataPropertyAssertion(:b :p "3"^^xsd:decimal)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:a Variable(:x) Variable(:a))
                    DataPropertyAtom(:b Variable(:x) Variable(:b))
                    BuiltInAtom(swrlb:divide Variable(:q) Variable(:a) Variable(:b))
                )
                Head(ClassAtom(:Hit Variable(:x)))
            )
        "#;
        let (c, excluded) = run_ofn_ex(non_terminating, Limits::default());
        assert!(!c.complete, "non-terminating decimal divide must decline");
        assert_eq!(c.consistency, Consistency::Unknown);
        assert!(
            excluded
                .iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should contain declined rule: {excluded:?}"
        );

        // Timezone-mixed dateTime comparison (offset vs local) must yield Unknown and decline.
        let tz_mixed = r#"
            Declaration(Class(:Hit))
            Declaration(DataProperty(:t1))
            Declaration(DataProperty(:t2))
            FunctionalDataProperty(:t1)
            FunctionalDataProperty(:t2)
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:t1 :p "2020-01-01T12:00:00Z"^^xsd:dateTime)
            DataPropertyAssertion(:t2 :p "2020-01-01T12:00:00"^^xsd:dateTime)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:t1 Variable(:x) Variable(:a))
                    DataPropertyAtom(:t2 Variable(:x) Variable(:b))
                    BuiltInAtom(swrlb:lessThan Variable(:a) Variable(:b))
                )
                Head(ClassAtom(:Hit Variable(:x)))
            )
        "#;
        let (c2, excluded2) = run_ofn_ex(tz_mixed, Limits::default());
        assert!(!c2.complete, "timezone-mixed dateTime compare must decline");
        assert_eq!(c2.consistency, Consistency::Unknown);
        assert!(
            excluded2
                .iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should contain declined rule: {excluded2:?}"
        );

        // Unknown datatype literal in swrlb:equal must yield Unknown and decline.
        let unknown_dt = r#"
            Declaration(Class(:Hit))
            Declaration(Datatype(:CustomNum))
            Declaration(DataProperty(:k))
            FunctionalDataProperty(:k)
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:k :p "01"^^:CustomNum)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:k Variable(:x) Variable(:v))
                    BuiltInAtom(swrlb:equal Variable(:v) "1"^^:CustomNum)
                )
                Head(ClassAtom(:Hit Variable(:x)))
            )
        "#;
        let (c3, excluded3) = run_ofn_ex(unknown_dt, Limits::default());
        assert!(!c3.complete, "unknown datatype built-in must decline");
        assert_eq!(c3.consistency, Consistency::Unknown);
        assert!(
            excluded3
                .iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should contain declined rule: {excluded3:?}"
        );
    }

    #[test]
    fn swrl_p0_xpath_rounding_mod_and_subtype_ranges() {
        // 1. XPath round: halves round toward +inf, preserving input type (xsd:decimal, xsd:double).
        let dec_neg_half = Literal::typed("-2.5", crate::vocab::XSD_DECIMAL);
        match builtins::eval(
            "http://www.w3.org/2003/11/swrlb#round",
            &[None, Some(&dec_neg_half)],
        ) {
            builtins::EvalResult::BindFirst(l) => {
                assert_eq!(l.datatype(), crate::vocab::XSD_DECIMAL);
                assert_eq!(l.value(), "-2");
            }
            _ => panic!("expected BindFirst(-2^^xsd:decimal)"),
        }
        let dbl_big = Literal::typed("1.0e300", "http://www.w3.org/2001/XMLSchema#double");
        match builtins::eval(
            "http://www.w3.org/2003/11/swrlb#ceiling",
            &[None, Some(&dbl_big)],
        ) {
            builtins::EvalResult::BindFirst(l) => {
                assert_eq!(l.datatype(), "http://www.w3.org/2001/XMLSchema#double");
                assert_eq!(
                    builtins::owl_literal_eq(&l, &dbl_big),
                    Some(true),
                    "large double ceiling must not saturate via i128: got {l:?}"
                );
            }
            _ => panic!("expected BindFirst for large double ceiling"),
        }
        let dbl_neg_half = Literal::typed("-0.5", "http://www.w3.org/2001/XMLSchema#double");
        match builtins::eval(
            "http://www.w3.org/2003/11/swrlb#round",
            &[None, Some(&dbl_neg_half)],
        ) {
            builtins::EvalResult::BindFirst(l) => {
                assert_eq!(l.datatype(), "http://www.w3.org/2001/XMLSchema#double");
                assert_eq!(l.value(), "-0");
            }
            _ => panic!("expected BindFirst(-0^^xsd:double)"),
        }
        // 2. XPath mod on decimal (previously returned False!).
        let d55 = Literal::typed("5.5", crate::vocab::XSD_DECIMAL);
        let d20 = Literal::typed("2.0", crate::vocab::XSD_DECIMAL);
        match builtins::eval(
            "http://www.w3.org/2003/11/swrlb#mod",
            &[None, Some(&d55), Some(&d20)],
        ) {
            builtins::EvalResult::BindFirst(l) => {
                assert_eq!(l.datatype(), crate::vocab::XSD_DECIMAL);
                assert_eq!(l.value(), "1.5");
            }
            _ => panic!("expected BindFirst(1.5^^xsd:decimal)"),
        }
        // 3. swrlb:stringLength on xsd:NMTOKEN and rdf:PlainLiteral without lang tag.
        let nmtok = Literal::typed("abc", "http://www.w3.org/2001/XMLSchema#NMTOKEN");
        match builtins::eval(
            "http://www.w3.org/2003/11/swrlb#stringLength",
            &[None, Some(&nmtok)],
        ) {
            builtins::EvalResult::BindFirst(l) => {
                assert_eq!(l.datatype(), crate::vocab::XSD_INTEGER);
                assert_eq!(l.value(), "3");
            }
            _ => panic!("expected BindFirst(3) for xsd:NMTOKEN"),
        }
        let plain = Literal::typed("hello@", crate::vocab::RDF_PLAIN_LITERAL);
        match builtins::eval(
            "http://www.w3.org/2003/11/swrlb#stringLength",
            &[None, Some(&plain)],
        ) {
            builtins::EvalResult::BindFirst(l) => {
                assert_eq!(l.datatype(), crate::vocab::XSD_INTEGER);
                assert_eq!(l.value(), "5");
            }
            _ => panic!("expected BindFirst(5) for rdf:PlainLiteral"),
        }

        // 4. OWL 2 subtype DataRangeAtoms (xsd:token <= xsd:string, xsd:dateTimeStamp <= xsd:dateTime,
        //    ComplementOf(xsd:string) excludes xsd:token, and custom DatatypeDefinition).
        let body = r#"
            Declaration(Class(:StringOk))
            Declaration(Class(:TimeOk))
            Declaration(Class(:AdultByDef))
            Declaration(Datatype(:AdultAge))
            Declaration(DataProperty(:tok))
            Declaration(DataProperty(:ts))
            Declaration(DataProperty(:age))
            FunctionalDataProperty(:tok)
            FunctionalDataProperty(:ts)
            FunctionalDataProperty(:age)
            DatatypeDefinition(:AdultAge DatatypeRestriction(xsd:integer xsd:minInclusive "18"^^xsd:integer))
            SubClassOf(:AdultByDef DataSomeValuesFrom(:age :AdultAge))
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:tok :p "alpha"^^xsd:token)
            DataPropertyAssertion(:ts :p "2020-01-01T00:00:00Z"^^xsd:dateTimeStamp)
            DataPropertyAssertion(:age :p "21"^^xsd:integer)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:tok Variable(:x) Variable(:v))
                    DataRangeAtom(xsd:string Variable(:v))
                )
                Head(ClassAtom(:StringOk Variable(:x)))
            )
            DLSafeRule(
                Body(
                    DataPropertyAtom(:tok Variable(:x) Variable(:v))
                    DataRangeAtom(DataComplementOf(xsd:string) Variable(:v))
                )
                Head(ClassAtom(owl:Nothing :p))
            )
            DLSafeRule(
                Body(
                    DataPropertyAtom(:ts Variable(:x) Variable(:v))
                    DataRangeAtom(xsd:dateTime Variable(:v))
                )
                Head(ClassAtom(:TimeOk Variable(:x)))
            )
            DLSafeRule(
                Body(
                    DataPropertyAtom(:age Variable(:x) Variable(:v))
                    DataRangeAtom(:AdultAge Variable(:v))
                )
                Head(ClassAtom(:AdultByDef Variable(:x)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        let types = ind_types(&sat, "p");
        assert!(types.contains(&ex("StringOk")), "xsd:token in xsd:string");
        assert!(
            types.contains(&ex("TimeOk")),
            "xsd:dateTimeStamp in xsd:dateTime"
        );
        assert!(
            types.contains(&ex("AdultByDef")),
            "custom DatatypeDefinition in DataRangeAtom"
        );
    }

    #[test]
    fn swrl_p2_aux_property_off_dl_reduce_prefix_and_avoids_all_iris() {
        assert!(
            !AUX_LINK_BASE.starts_with(dl_reduce::PREFIX),
            "AUX_LINK_BASE must not share dl_reduce::PREFIX"
        );
        let ax0 = K::Declaration(Entity::Class(Class::new(format!("{AUX_LINK_BASE}0"))));
        let ax1 = K::Declaration(Entity::NamedIndividual(NamedIndividual::new(format!(
            "{AUX_LINK_BASE}1"
        ))));
        let ax2 = K::Declaration(Entity::DataProperty(DataProperty::new(format!(
            "{AUX_LINK_BASE}2"
        ))));
        let rows: Vec<&K> = vec![&ax0, &ax1, &ax2];
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: std::cell::Cell::new(0),
        };
        let aux = fresh_aux_property(&rows, &s).unwrap().unwrap();
        assert_eq!(aux.as_str(), format!("{AUX_LINK_BASE}3"));
    }

    #[test]
    fn swrl_p1_check_or_bind_numeric_equality_declines_disagreements() {
        const XSD_DOUBLE: &str = "http://www.w3.org/2001/XMLSchema#double";
        let int1 = Literal::typed("1", crate::vocab::XSD_INTEGER);
        let int2 = Literal::typed("2", crate::vocab::XSD_INTEGER);
        let dec3 = Literal::typed("3.0", crate::vocab::XSD_DECIMAL);
        let dbl3 = Literal::typed("3.0e0", XSD_DOUBLE);
        let dbl4 = Literal::typed("4.0e0", XSD_DOUBLE);
        let dbl_pos0 = Literal::typed("0.0e0", XSD_DOUBLE);
        let dbl_neg0 = Literal::typed("-0.0e0", XSD_DOUBLE);
        let dbl_nan = Literal::typed("NaN", XSD_DOUBLE);
        let dbl1 = Literal::typed("1.0e0", XSD_DOUBLE);

        // Same-family equal (xsd:decimal 3.0 == xsd:integer 3) -> True
        assert!(matches!(
            builtins::eval(
                "http://www.w3.org/2003/11/swrlb#add",
                &[Some(&dec3), Some(&int1), Some(&int2)],
            ),
            builtins::EvalResult::True
        ));
        // Cross-family equal (xsd:double 3.0e0 vs xsd:integer 3) -> Unknown
        assert!(matches!(
            builtins::eval(
                "http://www.w3.org/2003/11/swrlb#add",
                &[Some(&dbl3), Some(&int1), Some(&int2)],
            ),
            builtins::EvalResult::Unknown
        ));
        // Cross-family ordered unequal (xsd:double 4.0e0 vs xsd:integer 3) -> False
        assert!(matches!(
            builtins::eval(
                "http://www.w3.org/2003/11/swrlb#add",
                &[Some(&dbl4), Some(&int1), Some(&int2)],
            ),
            builtins::EvalResult::False
        ));
        // +/-0 disagreement (-0.0e0 vs +0.0e0) -> Unknown
        assert!(matches!(
            builtins::eval(
                "http://www.w3.org/2003/11/swrlb#add",
                &[Some(&dbl_neg0), Some(&dbl_pos0), Some(&dbl_pos0)],
            ),
            builtins::EvalResult::Unknown
        ));
        // NaN vs NaN disagreement (divide(?z, 0e0, 0e0) with ?z = NaN) -> Unknown
        assert!(matches!(
            builtins::eval(
                "http://www.w3.org/2003/11/swrlb#divide",
                &[Some(&dbl_nan), Some(&dbl_pos0), Some(&dbl_pos0)],
            ),
            builtins::EvalResult::Unknown
        ));
        // Finite vs NaN (both OWL and XPath agree false) -> False
        assert!(matches!(
            builtins::eval(
                "http://www.w3.org/2003/11/swrlb#divide",
                &[Some(&dbl1), Some(&dbl_pos0), Some(&dbl_pos0)],
            ),
            builtins::EvalResult::False
        ));

        // End-to-end: FunctionalDataProperty(:v), DataPropertyAssertion(:v :p "3.0e0"^^xsd:double),
        // v(?x, ?a) ^ swrlb:add(?a, 1, 2) -> Hit(?x) must decline cleanly.
        let cross_family = r#"
            Declaration(Class(:Hit))
            Declaration(DataProperty(:v))
            FunctionalDataProperty(:v)
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:v :p "3.0e0"^^xsd:double)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:v Variable(:x) Variable(:a))
                    BuiltInAtom(swrlb:add Variable(:a) "1"^^xsd:integer "2"^^xsd:integer)
                )
                Head(ClassAtom(:Hit Variable(:x)))
            )
        "#;
        let (c1, ex1) = run_ofn_ex(cross_family, Limits::default());
        assert!(!c1.complete, "cross-family bound output must decline");
        assert_eq!(c1.consistency, Consistency::Unknown);
        assert!(
            ex1.iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should contain declined cross-family rule: {ex1:?}"
        );

        // End-to-end: -0.0e0 vs +0.0e0 bound output must decline cleanly.
        let signed_zero = r#"
            Declaration(Class(:Hit))
            Declaration(DataProperty(:v))
            FunctionalDataProperty(:v)
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:v :p "-0.0e0"^^xsd:double)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:v Variable(:x) Variable(:a))
                    BuiltInAtom(swrlb:add Variable(:a) "0.0e0"^^xsd:double "0.0e0"^^xsd:double)
                )
                Head(ClassAtom(:Hit Variable(:x)))
            )
        "#;
        let (c2, ex2) = run_ofn_ex(signed_zero, Limits::default());
        assert!(!c2.complete, "+/-0 bound output must decline");
        assert_eq!(c2.consistency, Consistency::Unknown);
        assert!(
            ex2.iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should contain declined +/-0 rule: {ex2:?}"
        );

        // End-to-end: NaN bound output (divide(?z, 0e0, 0e0) with ?z = NaN) must decline cleanly.
        let nan_case = r#"
            Declaration(Class(:Hit))
            Declaration(DataProperty(:v))
            FunctionalDataProperty(:v)
            Declaration(NamedIndividual(:p))
            DataPropertyAssertion(:v :p "NaN"^^xsd:double)
            DLSafeRule(
                Body(
                    DataPropertyAtom(:v Variable(:x) Variable(:z))
                    BuiltInAtom(swrlb:divide Variable(:z) "0e0"^^xsd:double "0e0"^^xsd:double)
                )
                Head(ClassAtom(:Hit Variable(:x)))
            )
        "#;
        let (c3, ex3) = run_ofn_ex(nan_case, Limits::default());
        assert!(!c3.complete, "NaN bound output must decline");
        assert_eq!(c3.consistency, Consistency::Unknown);
        assert!(
            ex3.iter()
                .any(|e| matches!(e.axiom, crate::model::AxiomKind::DlSafeRule(_))),
            "excluded should contain declined NaN rule: {ex3:?}"
        );
    }

    #[test]
    fn swrl_path_rule_anonymous_middle_witness_does_not_fire() {
        // R1(x, y) ^ R2(y, z) -> R3(x, z) is DL-safe: an anonymous middle witness y
        // from `a : ∃R1.(∃R2.{c})` must NOT trigger R3(a, c) or classify `a` as :Hit.
        let body = r#"
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:r1))
            Declaration(ObjectProperty(:r2))
            Declaration(ObjectProperty(:r3))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:c))
            ClassAssertion(
                ObjectSomeValuesFrom(:r1 ObjectSomeValuesFrom(:r2 ObjectOneOf(:c)))
                :a
            )
            SubClassOf(ObjectSomeValuesFrom(:r3 ObjectOneOf(:c)) :Hit)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:r1 Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:r2 Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r3 Variable(:x) Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            !ind_types(&sat, "a").contains(&ex("Hit")),
            "anonymous middle witness must NOT fire DL-safe path rule"
        );
    }

    #[test]
    fn swrl_path_rule_individual_aliases_fire() {
        // SameIndividual(:y1 :y2) bridges r1(:a, :y1) and r2(:y2, :c) for the DL-safe rule.
        let body = r#"
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:r1))
            Declaration(ObjectProperty(:r2))
            Declaration(ObjectProperty(:r3))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:y1))
            Declaration(NamedIndividual(:y2))
            Declaration(NamedIndividual(:c))
            ObjectPropertyAssertion(:r1 :a :y1)
            SameIndividual(:y1 :y2)
            ObjectPropertyAssertion(:r2 :y2 :c)
            SubClassOf(ObjectSomeValuesFrom(:r3 ObjectOneOf(:c)) :Hit)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:r1 Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:r2 Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r3 Variable(:x) Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            ind_types(&sat, "a").contains(&ex("Hit")),
            "SameIndividual alias must fire DL-safe path rule"
        );
    }

    #[test]
    fn swrl_path_rule_disjunctive_required_named_consequence() {
        // Forward chaining cannot commit to r1(a, b) or r1(a, c) individually, yet in
        // every model one of those named edges holds and joins with r2(b, d)/r2(c, d)
        // to force r3(a, d) and therefore Hit(a).
        let body = r#"
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:r1))
            Declaration(ObjectProperty(:r2))
            Declaration(ObjectProperty(:r3))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            Declaration(NamedIndividual(:d))
            ClassAssertion(
                ObjectUnionOf(
                    ObjectHasValue(:r1 :b)
                    ObjectHasValue(:r1 :c)
                )
                :a
            )
            ObjectPropertyAssertion(:r2 :b :d)
            ObjectPropertyAssertion(:r2 :c :d)
            SubClassOf(ObjectHasValue(:r3 :d) :Hit)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:r1 Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:r2 Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r3 Variable(:x) Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            ind_types(&sat, "a").contains(&ex("Hit")),
            "disjunctive named witness must fire DL-safe path rule"
        );
    }

    #[test]
    fn swrl_path_rule_fresh_guard_name_collision_avoids_used_iris() {
        use super::{NAMED_GUARD_BASE, fresh_guard_property};

        assert!(
            !NAMED_GUARD_BASE.starts_with(dl_reduce::PREFIX),
            "NAMED_GUARD_BASE must not share dl_reduce::PREFIX"
        );
        let g0 = format!("{NAMED_GUARD_BASE}0");
        let g1 = format!("{NAMED_GUARD_BASE}1");
        let ax0 = K::Declaration(Entity::ObjectProperty(crate::model::ObjectProperty::new(
            g0.clone(),
        )));
        let ax1 = K::Declaration(Entity::Class(Class::new(g1.clone())));
        let rows = vec![&ax0, &ax1];
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: std::cell::Cell::new(0),
        };
        let picked = fresh_guard_property(&rows, &s).unwrap().unwrap();
        assert_eq!(picked.as_str(), format!("{NAMED_GUARD_BASE}2"));

        // End-to-end: ontology already uses NAMED_GUARD_BASE + "0" in an unrelated
        // disjoint-property constraint with :r3, and must still classify cleanly.
        let body = format!(
            r#"
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:r1))
            Declaration(ObjectProperty(:r2))
            Declaration(ObjectProperty(:r3))
            Declaration(ObjectProperty(<{g0}>))
            DisjointObjectProperties(<{g0}> :r1)
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            ClassAssertion(
                ObjectUnionOf(
                    ObjectHasValue(:r1 :b)
                    ObjectHasValue(:r1 :b)
                )
                :a
            )
            ObjectPropertyAssertion(:r2 :b :c)
            SubClassOf(ObjectHasValue(:r3 :c) :Hit)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:r1 Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:r2 Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r3 Variable(:x) Variable(:z)))
            )
        "#
        );
        let (c, sat) = run_ofn(&body, Limits::default());
        assert!(
            c.complete,
            "collision guard must allow complete classification"
        );
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(ind_types(&sat, "a").contains(&ex("Hit")));
    }

    #[test]
    fn swrl_path_rule_upper_bound_certifies_union_equivalences() {
        // Mirrors ore_ont_15063: a path-shaped SWRL rule alongside Target ⊓ (DataHasValue ⊔ DataHasValue)
        // union equivalences where the unrestricted chain agrees with the complete OWL lower bound.
        let body = r#"
            Declaration(Class(:Target))
            Declaration(Class(:GroupA))
            Declaration(Class(:SubA))
            Declaration(ObjectProperty(:r13078))
            Declaration(ObjectProperty(:r77439))
            Declaration(ObjectProperty(:r0000))
            Declaration(DataProperty(:p))
            Declaration(NamedIndividual(:i1))
            Declaration(NamedIndividual(:i2))
            ObjectPropertyDomain(:r13078 :Target)
            ObjectPropertyRange(:r77439 :Target)
            ObjectPropertyDomain(:r0000 :Target)
            ObjectPropertyRange(:r0000 :Target)
            EquivalentClasses(
                :GroupA
                ObjectIntersectionOf(
                    :Target
                    ObjectUnionOf(
                        DataHasValue(:p "25"^^xsd:integer)
                        DataHasValue(:p "19"^^xsd:integer)
                    )
                )
            )
            EquivalentClasses(
                :SubA
                ObjectIntersectionOf(
                    :Target
                    DataHasValue(:p "25"^^xsd:integer)
                )
            )
            ClassAssertion(:Target :i1)
            DataPropertyAssertion(:p :i1 "25"^^xsd:integer)
            ObjectPropertyAssertion(:r77439 :i2 :i1)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:r77439 Variable(:y) Variable(:z))
                    ObjectPropertyAtom(:r13078 Variable(:x) Variable(:y))
                )
                Head(ObjectPropertyAtom(:r0000 Variable(:x) Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete certification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            c.taxonomy.is_subclass(&cls("SubA"), &cls("GroupA")),
            "SubA must be classified under GroupA"
        );
        assert!(ind_types(&sat, "i1").contains(&ex("GroupA")));
        assert!(ind_types(&sat, "i1").contains(&ex("SubA")));
    }

    #[test]
    fn swrl_p1_nested_negative_existential_thing_entails_hit() {
        // P1-1: Horn skips negative `∃r.⊤` (horn.rs:4215) and index.rs:6165 excludes it
        // from chain-selection seeds while only bare `∃r.⊤ ⊑ C` is rewritten to a range.
        // Path certification must decline when a generated chain head is read by a nested
        // negative `∃r.⊤` (here `A ⊓ ∃r.⊤ ⊑ Hit`) and fall through to derive `Hit(a)`.
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:p))
            Declaration(ObjectProperty(:q))
            Declaration(ObjectProperty(:r))
            Declaration(ObjectProperty(:u))
            FunctionalObjectProperty(:u)
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            ObjectPropertyAssertion(:p :a :b)
            ObjectPropertyAssertion(:q :b :c)
            ClassAssertion(:A :a)
            SubClassOf(
                ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r owl:Thing))
                :Hit
            )
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:p Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:q Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r Variable(:x) Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            ind_types(&sat, "a").contains(&ex("Hit")),
            "nested negative ∃r.⊤ must entail Hit(a) instead of being falsely certified absent"
        );
    }

    #[test]
    fn swrl_p1_simple_role_has_self_declines_path_cert_and_entails_hit() {
        // P1-2a: Emitting `p ∘ q ⊑ r` makes `:r` non-simple, which violates OWL 2 DL's
        // simple-role restriction on `ObjectHasSelf(:r) ⊑ Hit`. Path certification must
        // decline and let forward chaining / grounding derive `r(a, a)` -> `Hit(a)`.
        let body = r#"
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:p))
            Declaration(ObjectProperty(:q))
            Declaration(ObjectProperty(:r))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            ObjectPropertyAssertion(:p :a :b)
            ObjectPropertyAssertion(:q :b :a)
            SubClassOf(ObjectHasSelf(:r) :Hit)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:p Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:q Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r Variable(:x) Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            ind_types(&sat, "a").contains(&ex("Hit")),
            "ObjectHasSelf(:r) with p(a,b), q(b,a) and p∘q→r must entail Hit(a)"
        );
    }

    #[test]
    fn swrl_p1_irregular_guarded_chain_declines_and_grounds_cleanly() {
        // P1-2b: `r ∘ q ⊑ r` is left-recursive, but guarding it as `G ∘ r ∘ G ∘ q ∘ G ⊑ r`
        // places `r` in the interior and violates SROIQ regularity. The validator must
        // reject the guarded chain cleanly so Stage 4b grounding handles the disjunctive rule.
        let body = r#"
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:r))
            Declaration(ObjectProperty(:q))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            Declaration(NamedIndividual(:d))
            ClassAssertion(
                ObjectUnionOf(
                    ObjectHasValue(:r :b)
                    ObjectHasValue(:r :c)
                )
                :a
            )
            ObjectPropertyAssertion(:q :b :d)
            ObjectPropertyAssertion(:q :c :d)
            SubClassOf(ObjectHasValue(:r :d) :Hit)
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:r Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:q Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r Variable(:x) Variable(:z)))
            )
        "#;
        // Direct check that `G ∘ r ∘ G ∘ q ∘ G ⊑ r` is rejected by `path_axioms_sound_for_owl2_dl`.
        use super::NAMED_GUARD_BASE;
        use crate::model::{ObjectPropertyExpression, SubObjectPropertyExpression};
        let r = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("r")));
        let q = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("q")));
        let g = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(format!(
            "{NAMED_GUARD_BASE}0"
        )));
        let guarded_chain = vec![K::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![g.clone(), r.clone(), g.clone(), q, g]),
            r,
        )];
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let s = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: std::cell::Cell::new(0),
        };
        assert!(
            !super::path_axioms_sound_for_owl2_dl(&[], &guarded_chain, &s).unwrap(),
            "guarded chain G ∘ r ∘ G ∘ q ∘ G ⊑ r must be rejected as irregular"
        );

        // End-to-end: falls through cleanly to Stage 4b grounding and entails Hit(a).
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification via grounding");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            ind_types(&sat, "a").contains(&ex("Hit")),
            "disjunctive r(x,y) ∧ q(y,z) → r(x,z) must entail Hit(a) via Stage 4b grounding"
        );
    }

    #[test]
    fn swrl_p2_stage4a_exact_memory_refusal_falls_through_to_grounding() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // P2-3: A memory refusal while constructing the optional Stage 4a-exact encoding
        // (here triggered by `emit_guard_loops` cloning 2 MiB of pad individual IRIs twice
        // = 4 MiB while Stage 1's `low` is still live) must fall through to Stage 4b
        // grounding (which drops `low` and prunes the pad individuals) instead of aborting.
        let mut pad_decls = String::new();
        for idx in 0..4usize {
            let pad_iri = format!("http://ex.org/pad_{idx}_{}", "z".repeat(512 * 1024));
            pad_decls.push_str(&format!(
                "Declaration(NamedIndividual(<{pad_iri}>))\nClassAssertion(:Noise <{pad_iri}>)\n"
            ));
        }
        let base_body = format!(
            r#"
            Declaration(Class(:Hit))
            Declaration(Class(:Active))
            Declaration(Class(:Noise))
            DisjointClasses(:Active :Noise)
            Declaration(ObjectProperty(:r1))
            Declaration(ObjectProperty(:r2))
            Declaration(ObjectProperty(:r3))
            ObjectPropertyDomain(:r1 :Active)
            ObjectPropertyRange(:r1 :Active)
            ObjectPropertyDomain(:r2 :Active)
            ObjectPropertyRange(:r2 :Active)
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            Declaration(NamedIndividual(:d))
            {pad_decls}
            ClassAssertion(
                ObjectUnionOf(
                    ObjectHasValue(:r1 :b)
                    ObjectHasValue(:r1 :c)
                )
                :a
            )
            ObjectPropertyAssertion(:r2 :b :d)
            ObjectPropertyAssertion(:r2 :c :d)
            SubClassOf(ObjectHasValue(:r3 :d) :Hit)
        "#
        );
        let body = format!(
            r#"
            {base_body}
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:r1 Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:r2 Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r3 Variable(:x) Variable(:z)))
            )
        "#
        );
        // Self-calibrate: measure single-saturation peak without the rule, then set a
        // cap 2.5 MiB above it — plenty for Stage 1 and Stage 4b (which drops `low` before
        // running), but strictly below Stage 4a-exact's `low + 4 MiB guard loops` peak.
        let (base_c, _) = run_ofn(&base_body, Limits::default());
        let cap = base_c
            .stats
            .peak_memory
            .saturating_mul(2)
            .saturating_add(2 * 1024 * 1024);
        let granted = Arc::new(AtomicUsize::new(0));
        let refused = Arc::new(AtomicUsize::new(0));
        let g_cb = granted.clone();
        let r_cb = refused.clone();
        let limits = Limits {
            charge: Some(Arc::new(move |bytes| {
                let cur = g_cb.load(Ordering::Relaxed);
                if cur.saturating_add(bytes) > cap {
                    r_cb.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                g_cb.store(cur + bytes, Ordering::Relaxed);
                true
            })),
            ..Limits::default()
        };
        let (c, sat) = run_ofn(&body, limits);
        assert!(
            refused.load(Ordering::Relaxed) >= 1,
            "test must actually exercise a memory refusal during Stage 4a-exact"
        );
        assert!(
            c.complete,
            "Stage 4a-exact memory refusal must fall through to Stage 4b grounding cleanly"
        );
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            ind_types(&sat, "a").contains(&ex("Hit")),
            "Stage 4b fallback must still entail Hit(a)"
        );
    }

    #[test]
    fn swrl_p1_tautological_top_union_filler_declines_path_cert_and_entails_hit() {
        // P1-1: `A ⊓ ∃r.(⊤ ⊔ B) ⊑ Hit` with `p(x,y) ∧ q(y,z) → r(x,z)`.
        // Horn reduces `⊤ ⊔ B` to `TOP`, so `∃r.(⊤ ⊔ B)` in a negative conjunction is
        // skipped by Horn. `path_axioms_sound_for_owl2_dl` must recognize tautological
        // `TOP` fillers via `is_horn_top_filler` and decline path certification so
        // forward chaining / grounding entails `Hit(a)`.
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:B))
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:p))
            Declaration(ObjectProperty(:q))
            Declaration(ObjectProperty(:r))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            ClassAssertion(:A :a)
            ObjectPropertyAssertion(:p :a :b)
            ObjectPropertyAssertion(:q :b :c)
            SubClassOf(
                ObjectIntersectionOf(
                    :A
                    ObjectSomeValuesFrom(:r ObjectUnionOf(owl:Thing :B))
                )
                :Hit
            )
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:p Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:q Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r Variable(:x) Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            ind_types(&sat, "a").contains(&ex("Hit")),
            "nested negative ∃r.(⊤ ⊔ B) must entail Hit(a) instead of being falsely certified absent"
        );
    }

    #[test]
    fn swrl_p1_tautological_data_min_zero_filler_declines_path_cert_and_entails_hit() {
        // P1-1: `A ⊓ ∃r.(≥ 0 d.xsd:int) ⊑ Hit` with `p(x,y) ∧ q(y,z) → r(x,z)`.
        // `dt_node` folds `DataMinCardinality(0, :d, xsd:int)` to `TOP`, so
        // `is_horn_top_filler` must recognize it and decline path certification.
        let body = r#"
            Declaration(Class(:A))
            Declaration(Class(:Hit))
            Declaration(ObjectProperty(:p))
            Declaration(ObjectProperty(:q))
            Declaration(ObjectProperty(:r))
            Declaration(DataProperty(:d))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            ClassAssertion(:A :a)
            ObjectPropertyAssertion(:p :a :b)
            ObjectPropertyAssertion(:q :b :c)
            SubClassOf(
                ObjectIntersectionOf(
                    :A
                    ObjectSomeValuesFrom(:r DataMinCardinality(0 :d xsd:int))
                )
                :Hit
            )
            DLSafeRule(
                Body(
                    ObjectPropertyAtom(:p Variable(:x) Variable(:y))
                    ObjectPropertyAtom(:q Variable(:y) Variable(:z))
                )
                Head(ObjectPropertyAtom(:r Variable(:x) Variable(:z)))
            )
        "#;
        let (c, sat) = run_ofn(body, Limits::default());
        assert!(c.complete, "expected complete classification");
        assert_eq!(c.consistency, Consistency::Consistent);
        assert!(
            ind_types(&sat, "a").contains(&ex("Hit")),
            "nested negative ∃r.(≥ 0 d.xsd:int) must entail Hit(a) instead of being falsely certified absent"
        );
    }

    #[test]
    fn swrl_p1_equiv_endpoint_chain_rejected_as_irregular() {
        // P1-2a: `EquivalentObjectProperties(:r :s)` + `s ∘ q ⊑ r` is irregular in OWL 2 DL
        // because recursive chain endpoints require syntactic equality (`s == r`), not mere
        // equivalence (`s ≡ r`).
        use crate::model::{ObjectPropertyExpression, SubObjectPropertyExpression};
        let r = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("r")));
        let s_prop = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("s")));
        let q = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("q")));
        let owl_equiv = K::EquivalentObjectProperties([r.clone(), s_prop.clone()].into());
        let extra_chain = vec![K::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![s_prop, q]),
            r,
        )];
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let scratch = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: std::cell::Cell::new(0),
        };
        assert!(
            !super::path_axioms_sound_for_owl2_dl(&[&owl_equiv], &extra_chain, &scratch).unwrap(),
            "EquivalentObjectProperties(:r :s) + s ∘ q ⊑ r must be rejected as irregular"
        );
    }

    #[test]
    fn swrl_p1_min_card_zero_filler_has_self_rejected() {
        // P1-2b: `ObjectMinCardinality(0, :u, ObjectHasSelf(:r))` nests a simple-role
        // restriction (`ObjectHasSelf(:r)`) inside a min-0 cardinality filler. The validator
        // must recurse into min-0 fillers and reject when `p ∘ q ⊑ r` makes `:r` non-simple.
        use crate::model::{
            Class, ClassExpression as C, ObjectPropertyExpression, SubObjectPropertyExpression,
        };
        let p = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("p")));
        let q = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("q")));
        let r = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("r")));
        let u = ObjectPropertyExpression::Property(crate::model::ObjectProperty::new(ex("u")));
        let owl_min0 = K::SubClassOf(
            C::Class(Class::new(ex("A"))),
            C::ObjectMinCardinality(0, u, Some(Box::new(C::ObjectHasSelf(r.clone())))),
        );
        let extra_chain = vec![K::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![p, q]),
            r,
        )];
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let scratch = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: std::cell::Cell::new(0),
        };
        assert!(
            !super::path_axioms_sound_for_owl2_dl(&[&owl_min0], &extra_chain, &scratch).unwrap(),
            "ObjectHasSelf(:r) nested inside ObjectMinCardinality(0, :u, ...) must be rejected"
        );
    }

    #[test]
    fn swrl_disjointness_groups_wide_lists_overlapping_repeated_aliases_and_literals() {
        // 1. Wide SWRL DisjointClasses (500 classes) + wide DifferentIndividuals (500 individuals)
        //    under a modest memory cap that would refuse quadratic pairwise tables, verifying
        //    both linear scaling and exact SWRL rule firing on DifferentIndividuals + complement.
        let mut wide = String::from("DisjointClasses(");
        for i in 0..500 {
            wide.push_str(&format!(":C{i} "));
        }
        wide.push_str(")\nDifferentIndividuals(");
        for i in 0..500 {
            wide.push_str(&format!(":i{i} "));
        }
        wide.push_str(
            ")\n\
             ClassAssertion(:C0 :i0)\n\
             ClassAssertion(:C499 :i499)\n\
             DLSafeRule(\
                 Body(\
                     ClassAtom(:C0 Variable(:x))\
                     ClassAtom(:C499 Variable(:y))\
                     DifferentIndividualsAtom(Variable(:x) Variable(:y))\
                 )\
                 Head(ClassAtom(:WideDiffHit Variable(:x)))\
             )\n\
             DLSafeRule(\
                 Body(\
                     ClassAtom(:C0 Variable(:x))\
                     ClassAtom(ObjectComplementOf(:C499) Variable(:x))\
                 )\
                 Head(ClassAtom(:WideComplHit Variable(:x)))\
             )\n",
        );
        let (_, wide_sat) = run_ofn(
            &wide,
            Limits {
                max_memory: Some(32 * 1024 * 1024),
                ..Limits::default()
            },
        );
        let i0_types = ind_types(&wide_sat, "i0");
        assert!(
            i0_types.contains(&ex("WideDiffHit")),
            "wide DifferentIndividuals group must prove i0 != i499"
        );
        assert!(
            i0_types.contains(&ex("WideComplHit")),
            "wide DisjointClasses group must prove i0 : ¬C499"
        );

        // 2. Overlapping groups, equality aliases formed after declaration, entailed disjoint
        //    types across aliases, and owl:Nothing handling in `ind_disjoint_from_class`.
        let aliases = r#"
            Declaration(Class(:GroupA))
            Declaration(Class(:GroupR))
            Declaration(Class(:T1))
            Declaration(Class(:T2))
            Declaration(Class(:T3))
            Declaration(Class(:SubT1))
            Declaration(Class(:DiffFromB))
            Declaration(Class(:DiffFromC))
            Declaration(Class(:DiffFromG))
            Declaration(Class(:NotNothing))
            Declaration(ObjectProperty(:f))
            Declaration(NamedIndividual(:root))
            Declaration(NamedIndividual(:a))
            Declaration(NamedIndividual(:b))
            Declaration(NamedIndividual(:c))
            Declaration(NamedIndividual(:d))
            Declaration(NamedIndividual(:h))
            Declaration(NamedIndividual(:e))
            Declaration(NamedIndividual(:e_alias))
            Declaration(NamedIndividual(:g))
            DifferentIndividuals(:a :c :d)
            DifferentIndividuals(:c :h)
            SameIndividual(:a :b)
            FunctionalObjectProperty(:f)
            ObjectPropertyAssertion(:f :root :e)
            ObjectPropertyAssertion(:f :root :e_alias)
            DisjointClasses(:GroupA :GroupR :T1 :T2)
            DisjointClasses(:T2 :T3)
            SubClassOf(:SubT1 :T1)
            ClassAssertion(:GroupR :root)
            ClassAssertion(:SubT1 :e)
            ClassAssertion(:T2 :g)
            ClassAssertion(:GroupA :a)
            ClassAssertion(:GroupA :b)
            ClassAssertion(:GroupA :c)
            ClassAssertion(:GroupA :d)
            ClassAssertion(:GroupA :h)

            DLSafeRule(
                Body(ClassAtom(:GroupA Variable(:x)) DifferentIndividualsAtom(:b Variable(:x)))
                Head(ClassAtom(:DiffFromB Variable(:x)))
            )
            DLSafeRule(
                Body(ClassAtom(:GroupA Variable(:x)) DifferentIndividualsAtom(:c Variable(:x)))
                Head(ClassAtom(:DiffFromC Variable(:x)))
            )
            DLSafeRule(
                Body(
                    ClassAtom(:T1 Variable(:x))
                    ClassAtom(:T2 Variable(:y))
                    DifferentIndividualsAtom(Variable(:x) Variable(:y))
                )
                Head(ClassAtom(:DiffFromG Variable(:x)))
            )
            DLSafeRule(
                Body(
                    ClassAtom(:GroupA Variable(:x))
                    ClassAtom(ObjectComplementOf(owl:Nothing) Variable(:x))
                )
                Head(ClassAtom(:NotNothing Variable(:x)))
            )
        "#;
        let (alias_cls, alias_sat) = run_ofn(aliases, Limits::default());
        assert!(
            alias_cls.complete,
            "aliases test must complete, excluded={:?}",
            alias_sat.excluded()
        );
        assert_eq!(alias_cls.consistency, Consistency::Consistent);
        assert!(
            !ind_types(&alias_sat, "a").contains(&ex("DiffFromB"))
                && !ind_types(&alias_sat, "b").contains(&ex("DiffFromB")),
            "equal representatives a == b must preserve diff(a, b) == false"
        );
        assert!(
            ind_types(&alias_sat, "c").contains(&ex("DiffFromB"))
                && ind_types(&alias_sat, "d").contains(&ex("DiffFromB")),
            "alias b == a formed after DifferentIndividuals(:a :c :d) must prove b != c and b != d"
        );
        assert!(
            ind_types(&alias_sat, "h").contains(&ex("DiffFromC"))
                && ind_types(&alias_sat, "b").contains(&ex("DiffFromC")),
            "overlapping DifferentIndividuals groups (:a :c :d) and (:c :h) must both fire"
        );
        assert!(
            ind_types(&alias_sat, "e_alias").contains(&ex("DiffFromG")),
            "entailed disjoint types across functional-property alias e == e_alias must prove e_alias != g"
        );
        assert!(
            ind_types(&alias_sat, "a").contains(&ex("NotNothing")),
            "owl:Nothing complement must hold for every individual"
        );

        // 3. Equal-valued literals with different lexical forms (`"01"^^xsd:integer`,
        //    `"1.0"^^xsd:decimal`, `"1"^^xsd:integer`) plus alias propagation.
        let lits = r#"
            Declaration(Class(:Tag))
            Declaration(Class(:HasScoreOne))
            Declaration(DataProperty(:score))
            Declaration(NamedIndividual(:e))
            Declaration(NamedIndividual(:e_alias))
            Declaration(NamedIndividual(:g))
            SameIndividual(:e :e_alias)
            ClassAssertion(:Tag :e)
            ClassAssertion(:Tag :e_alias)
            ClassAssertion(:Tag :g)
            DataPropertyAssertion(:score :e "01"^^xsd:integer)
            DataPropertyAssertion(:score :g "1.0"^^xsd:decimal)
            DLSafeRule(
                Body(
                    ClassAtom(:Tag Variable(:x))
                    DataPropertyAtom(:score Variable(:x) "1"^^xsd:integer)
                )
                Head(ClassAtom(:HasScoreOne Variable(:x)))
            )
        "#;
        let (lit_cls, lit_sat) = run_ofn(lits, Limits::default());
        assert!(
            lit_cls.complete,
            "literals test must complete, excluded={:?}",
            lit_sat.excluded()
        );
        assert_eq!(lit_cls.consistency, Consistency::Consistent);
        for who in ["e", "e_alias", "g"] {
            assert!(
                ind_types(&lit_sat, who).contains(&ex("HasScoreOne")),
                "{who} must match \"1\"^^xsd:integer via OWL data-value equality"
            );
        }

        // 4. Direct Facts::build check for `DifferentIndividuals(:a :b :c)` combined with
        //    `SameIndividual(:a :b)`: equal representatives still have `diff(a, b) == false`,
        //    while both aliases remain distinct from `:c`.
        {
            let alias_src = "Prefix(:=<http://ex.org/>)\nOntology(\n\
                 DifferentIndividuals(:a :b :c)\n\
                 SameIndividual(:a :b)\n)";
            let alias_doc = ofn_read::parse(alias_src).unwrap();
            let kinds: Vec<&K> = alias_doc.axioms.iter().map(|a| &a.kind).collect();
            let sat = Saturation::new();
            let inds = vec![
                NamedIndividual::new(ex("a")),
                NamedIndividual::new(ex("b")),
                NamedIndividual::new(ex("c")),
            ];
            let meter = super::Meter::new(None);
            let limits = Limits::default();
            let scratch = super::Scratch {
                meter: &meter,
                limits: &limits,
                work: std::cell::Cell::new(0),
            };
            let facts = super::Facts::build(&inds, &sat, &kinds, &scratch)
                .unwrap()
                .expect("Facts::build succeeds");
            assert_eq!(facts.diff(0, 1, &scratch).unwrap(), Some(false));
            assert_eq!(facts.diff(0, 2, &scratch).unwrap(), Some(true));
            assert_eq!(facts.diff(1, 2, &scratch).unwrap(), Some(true));
        }

        // 5. Repeated classes in DisjointClasses / DisjointUnion set the repeated-position flag
        //    so `Facts::ind_disjoint_from_class` and `Facts::diff` treat the repeated class as
        //    self-disjoint, while preserving binary complement and bottom-intersection sources.
        let rep_src = "Prefix(:=<http://ex.org/>)\nOntology(\n\
             DisjointClasses(:R :R :S)\n\
             DisjointUnion(:U :Q :Q :W)\n\
             SubClassOf(:K ObjectComplementOf(:K))\n\
             SubClassOf(:P ObjectComplementOf(:V))\n\
             SubClassOf(ObjectIntersectionOf(:M :N) owl:Nothing)\n\
             Declaration(NamedIndividual(:u))\n)";
        let rep_doc = ofn_read::parse(rep_src).unwrap();
        let kinds: Vec<&K> = rep_doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.classify(&kinds, None, &Limits::default()).unwrap();
        let inds = vec![NamedIndividual::new(ex("u"))];
        let meter = super::Meter::new(None);
        let limits = Limits::default();
        let scratch = super::Scratch {
            meter: &meter,
            limits: &limits,
            work: std::cell::Cell::new(0),
        };
        let facts = super::Facts::build(&inds, &sat, &kinds, &scratch)
            .unwrap()
            .expect("Facts::build succeeds");
        for cls in ["R", "Q", "K"] {
            let iri = ex(cls);
            let p = facts
                .disjoint_class_groups
                .get(iri.as_str())
                .expect("repeated class must be indexed");
            assert_eq!(
                super::Facts::class_postings_clash(true, p, p, &scratch).unwrap(),
                Some(true),
                "repeated class {cls} must self-clash"
            );
        }
        let ps = facts.disjoint_class_groups.get(ex("S").as_str()).unwrap();
        let pr = facts.disjoint_class_groups.get(ex("R").as_str()).unwrap();
        let pp = facts.disjoint_class_groups.get(ex("P").as_str()).unwrap();
        let pv = facts.disjoint_class_groups.get(ex("V").as_str()).unwrap();
        let pm = facts.disjoint_class_groups.get(ex("M").as_str()).unwrap();
        let pn = facts.disjoint_class_groups.get(ex("N").as_str()).unwrap();
        assert_eq!(
            super::Facts::class_postings_clash(true, ps, ps, &scratch).unwrap(),
            Some(false),
            "non-repeated class S must not self-clash"
        );
        assert_eq!(
            super::Facts::class_postings_clash(false, pr, ps, &scratch).unwrap(),
            Some(true),
            "distinct members R and S in the same group must clash"
        );
        assert_eq!(
            super::Facts::class_postings_clash(false, pp, pv, &scratch).unwrap(),
            Some(true),
            "binary complement source P <= !V must clash"
        );
        assert_eq!(
            super::Facts::class_postings_clash(false, pm, pn, &scratch).unwrap(),
            Some(true),
            "binary bottom-intersection source M & N <= owl:Nothing must clash"
        );
        assert_eq!(
            facts
                .ind_disjoint_from_class(0, crate::vocab::OWL_NOTHING, &scratch)
                .unwrap(),
            Some(true),
            "owl:Nothing must always be reported disjoint from any individual"
        );
    }
}
