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
use super::dtcheck::range::{Defs, Fail as DtFail, Ranges, Rid};
use super::dtcheck::value::{self as dtval, DVal};
use super::*;
use crate::transform::Meter;
use AxiomKind as K;
use ClassExpression as C;
use DataRange as R;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, Zero};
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

impl Scratch<'_> {
    fn spend(&self, n: usize) -> Result<bool, Error> {
        let before = self.work.get();
        let now = before.saturating_add(n);
        self.work.set(now);
        if before / RANGE_POLL_STEP != now / RANGE_POLL_STEP {
            poll(self.limits)?;
        }
        Ok(now <= SWRL_WORK_BUDGET)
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

fn singleton(ind: &NamedIndividual) -> C {
    let mut set = BTreeSet::new();
    set.insert(Individual::Named(ind.clone()));
    C::ObjectOneOf(set)
}

fn intersect_ces(parts: Vec<C>) -> C {
    let mut flat = BTreeSet::new();
    for p in parts {
        match p {
            C::Class(c) if c.as_str() == crate::vocab::OWL_THING => {}
            C::ObjectIntersectionOf(cs) => flat.extend(cs),
            other => {
                flat.insert(other);
            }
        }
    }
    match flat.len() {
        0 => thing(),
        1 => flat.into_iter().next().expect("len 1"),
        _ => C::ObjectIntersectionOf(flat),
    }
}

fn intersect_drs(parts: Vec<R>) -> R {
    let mut flat = BTreeSet::new();
    for p in parts {
        match p {
            R::Datatype(d) if d.as_str() == crate::vocab::RDFS_LITERAL => {}
            R::IntersectionOf(rs) => flat.extend(rs),
            other => {
                flat.insert(other);
            }
        }
    }
    match flat.len() {
        0 => R::Datatype(Datatype::literal()),
        1 => flat.into_iter().next().expect("len 1"),
        _ => R::IntersectionOf(flat),
    }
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

    fn parse_special_f64(lex: &str) -> Option<f64> {
        match lex {
            "INF" | "+INF" => Some(f64::INFINITY),
            "-INF" => Some(f64::NEG_INFINITY),
            "NaN" => Some(f64::NAN),
            _ => None,
        }
    }

    fn parse_num(lit: &Literal) -> ParseNum {
        let dval = match dtval::of_literal(lit) {
            Ok(v) => v,
            Err(_) => return ParseNum::Unknown,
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
            "float" => {
                let v = match parse_special_f64(lex) {
                    Some(f) => f as f32,
                    None => match lex.parse::<f32>() {
                        Ok(f) => f,
                        Err(_) => return ParseNum::Unknown,
                    },
                };
                ParseNum::Ok(Num::Float(v))
            }
            "double" => {
                let v = match parse_special_f64(lex) {
                    Some(f) => f,
                    None => match lex.parse::<f64>() {
                        Ok(f) => f,
                        Err(_) => return ParseNum::Unknown,
                    },
                };
                ParseNum::Ok(Num::Double(v))
            }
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

    enum ParseStr {
        Ok(String),
        NotString,
        Unknown,
    }

    fn parse_string(lit: &Literal) -> ParseStr {
        match dtval::of_literal(lit) {
            Ok(DVal::Str(s)) => ParseStr::Ok(s),
            Ok(_) => ParseStr::NotString,
            Err(_) => ParseStr::Unknown,
        }
    }

    enum ParseBool {
        Ok(bool),
        NotBool,
        Unknown,
    }

    fn parse_bool(lit: &Literal) -> ParseBool {
        match dtval::of_literal(lit) {
            Ok(DVal::Bool(b)) => ParseBool::Ok(b),
            Ok(_) => ParseBool::NotBool,
            Err(_) => ParseBool::Unknown,
        }
    }

    /// Exact OWL 2 value-space identity using `dtcheck::value::of_literal`.
    ///
    /// Keeps `owl:real`/`xsd:decimal`/`xsd:integer` strictly disjoint from `xsd:double`
    /// and `xsd:float`, respects string/dateTime/PlainLiteral subtype chains, and returns
    /// `None` whenever either literal is ill-typed, uses an unknown datatype, or exceeds
    /// the checker's exact-digit cap.
    pub(super) fn owl_literal_eq(a: &Literal, b: &Literal) -> Option<bool> {
        let va = dtval::of_literal(a).ok()?;
        let vb = dtval::of_literal(b).ok()?;
        Some(va == vb)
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

    fn eval_comparison(op: &str, a: &Literal, b: &Literal) -> EvalResult {
        let (Ok(va), Ok(vb)) = (dtval::of_literal(a), dtval::of_literal(b)) else {
            return EvalResult::Unknown;
        };
        if let (ParseNum::Ok(na), ParseNum::Ok(nb)) = (parse_num(a), parse_num(b)) {
            let cmp = xpath_cmp_num(&na, &nb);
            return match op {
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
            };
        }
        let ord = match (&va, &vb) {
            (DVal::Real(qa), DVal::Real(qb)) => Some(qa.cmp(qb)),
            (
                DVal::Real(_) | DVal::Float(_) | DVal::Double(_),
                DVal::Real(_) | DVal::Float(_) | DVal::Double(_),
            ) => {
                // A numeric operand (such as an owl:rational) could not be promoted.
                return EvalResult::Unknown;
            }
            (DVal::Str(sa), DVal::Str(sb)) => Some(sa.cmp(sb)),
            (DVal::Lang(sa, ta), DVal::Lang(sb, tb)) if ta == tb => Some(sa.cmp(sb)),
            (DVal::Bool(ba), DVal::Bool(bb)) => Some(ba.cmp(bb)),
            (DVal::Time(qa, oa), DVal::Time(qb, ob)) => {
                if oa.is_some() == ob.is_some() {
                    Some(qa.cmp(qb))
                } else {
                    return EvalResult::Unknown;
                }
            }
            _ => None,
        };
        let holds = match op {
            "equal" => ord.map_or(va == vb, |o| o == CmpOrdering::Equal),
            "notEqual" => ord.map_or(va != vb, |o| o != CmpOrdering::Equal),
            "lessThanOrEqual" | "greaterThanOrEqual" if va == vb => true,
            _ if matches!(
                (&va, &vb),
                (DVal::Lang(..), DVal::Lang(..) | DVal::Str(_)) | (DVal::Str(_), DVal::Lang(..))
            ) && ord.is_none() =>
            {
                return EvalResult::Unknown;
            }
            "lessThan" => ord == Some(CmpOrdering::Less),
            "lessThanOrEqual" => matches!(ord, Some(CmpOrdering::Less | CmpOrdering::Equal)),
            "greaterThan" => ord == Some(CmpOrdering::Greater),
            "greaterThanOrEqual" => matches!(ord, Some(CmpOrdering::Greater | CmpOrdering::Equal)),
            _ => return EvalResult::Unknown,
        };
        if holds {
            EvalResult::True
        } else {
            EvalResult::False
        }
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

    pub(super) fn eval(iri: &str, args: &[Option<&Literal>]) -> EvalResult {
        let Some(local) = iri.strip_prefix(SWRLB) else {
            return EvalResult::Unknown;
        };
        let check_or_bind = |slot0: Option<&Literal>, computed: Literal| -> EvalResult {
            match slot0 {
                Some(existing) => {
                    if let (ParseNum::Ok(ne), ParseNum::Ok(nc)) =
                        (parse_num(existing), parse_num(&computed))
                    {
                        match xpath_cmp_num(&ne, &nc) {
                            NumCmp::Ord(CmpOrdering::Equal) => {
                                if same_num_family(&ne, &nc)
                                    && owl_literal_eq(existing, &computed) == Some(true)
                                {
                                    EvalResult::True
                                } else {
                                    // Cross-family numeric equality (e.g. xsd:double vs xsd:integer)
                                    // or OWL/XPath disagreement (e.g. -0.0 vs +0.0): decline cleanly.
                                    EvalResult::Unknown
                                }
                            }
                            NumCmp::Ord(CmpOrdering::Less | CmpOrdering::Greater) => {
                                EvalResult::False
                            }
                            NumCmp::Unordered => {
                                // NaN: XPath op:numeric-equal is false, while OWL 2 identity
                                // equates NaN with NaN in the same floating-point family.
                                if owl_literal_eq(existing, &computed) == Some(false) {
                                    EvalResult::False
                                } else {
                                    EvalResult::Unknown
                                }
                            }
                            NumCmp::Unknown => EvalResult::Unknown,
                        }
                    } else {
                        match owl_literal_eq(existing, &computed) {
                            Some(true) => EvalResult::True,
                            Some(false) => EvalResult::False,
                            None => EvalResult::Unknown,
                        }
                    }
                }
                None => {
                    if matches!(
                        parse_num(&computed),
                        ParseNum::Ok(Num::Float(f)) if f.is_nan()
                    ) || matches!(
                        parse_num(&computed),
                        ParseNum::Ok(Num::Double(d)) if d.is_nan()
                    ) {
                        EvalResult::Unknown
                    } else {
                        EvalResult::BindFirst(computed)
                    }
                }
            }
        };
        match local {
            "equal" | "notEqual" | "lessThan" | "lessThanOrEqual" | "greaterThan"
            | "greaterThanOrEqual" => {
                if args.len() != 2 {
                    return EvalResult::Unknown;
                }
                let (Some(a), Some(b)) = (args[0], args[1]) else {
                    return EvalResult::Defer;
                };
                eval_comparison(local, a, b)
            }
            "add" | "multiply" => {
                if args.len() < 3 {
                    return EvalResult::Unknown;
                }
                if args[1..].iter().any(Option::is_none) {
                    return EvalResult::Defer;
                }
                let mut iter = args[1..].iter().flatten();
                let first = iter.next().expect("args.len() >= 3");
                let mut acc = match parse_num(first) {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return EvalResult::False,
                    ParseNum::Unknown => return EvalResult::Unknown,
                };
                for lit in iter {
                    let n = match parse_num(lit) {
                        ParseNum::Ok(n) => n,
                        ParseNum::NotNumeric => return EvalResult::False,
                        ParseNum::Unknown => return EvalResult::Unknown,
                    };
                    let Some(next) = binop_add_mul(local, acc, n) else {
                        return EvalResult::Unknown;
                    };
                    acc = next;
                }
                check_or_bind(args[0], num_literal(acc))
            }
            "subtract" | "divide" | "integerDivide" | "mod" => {
                if args.len() != 3 {
                    return EvalResult::Unknown;
                }
                let (Some(a), Some(b)) = (args[1], args[2]) else {
                    return EvalResult::Defer;
                };
                let na = match parse_num(a) {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return EvalResult::False,
                    ParseNum::Unknown => return EvalResult::Unknown,
                };
                let nb = match parse_num(b) {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return EvalResult::False,
                    ParseNum::Unknown => return EvalResult::Unknown,
                };
                let res = match local {
                    "subtract" => match (na, nb) {
                        (Num::Int(x), Num::Int(y)) => {
                            let r = x - y;
                            if (r.bits() as usize) > MAX_NUM_BITS {
                                return EvalResult::Unknown;
                            }
                            Num::Int(r)
                        }
                        (
                            a @ (Num::Int(_) | Num::Decimal(_)),
                            b @ (Num::Int(_) | Num::Decimal(_)),
                        ) => {
                            let (Some(da), Some(db)) = (to_decimal(&a), to_decimal(&b)) else {
                                return EvalResult::Unknown;
                            };
                            let Some(r) = da.sub(&db) else {
                                return EvalResult::Unknown;
                            };
                            Num::Decimal(r)
                        }
                        (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                            let (Some(da), Some(db)) = (to_f64(&a), to_f64(&b)) else {
                                return EvalResult::Unknown;
                            };
                            Num::Double(da - db)
                        }
                        (a @ Num::Float(_), b) | (a, b @ Num::Float(_)) => {
                            let (Some(fa), Some(fb)) = (to_f32(&a), to_f32(&b)) else {
                                return EvalResult::Unknown;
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
                                return EvalResult::Unknown;
                            };
                            match da.div(&db) {
                                Ok(Some(r)) => Num::Decimal(r),
                                Ok(None) => return EvalResult::Unknown,
                                Err(()) => return EvalResult::False,
                            }
                        }
                        (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                            let (Some(da), Some(db)) = (to_f64(&a), to_f64(&b)) else {
                                return EvalResult::Unknown;
                            };
                            Num::Double(da / db)
                        }
                        (a @ Num::Float(_), b) | (a, b @ Num::Float(_)) => {
                            let (Some(fa), Some(fb)) = (to_f32(&a), to_f32(&b)) else {
                                return EvalResult::Unknown;
                            };
                            Num::Float(fa / fb)
                        }
                    },
                    "integerDivide" => match (na, nb) {
                        (Num::Int(x), Num::Int(y)) => {
                            if y.is_zero() {
                                return EvalResult::False;
                            }
                            Num::Int(x / y)
                        }
                        (
                            a @ (Num::Int(_) | Num::Decimal(_)),
                            b @ (Num::Int(_) | Num::Decimal(_)),
                        ) => {
                            let (Some(da), Some(db)) = (to_decimal(&a), to_decimal(&b)) else {
                                return EvalResult::Unknown;
                            };
                            match da.idiv(&db) {
                                Ok(Some(q)) => Num::Int(q),
                                Ok(None) => return EvalResult::Unknown,
                                Err(()) => return EvalResult::False,
                            }
                        }
                        (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                            let (Some(da), Some(db)) = (to_f64(&a), to_f64(&b)) else {
                                return EvalResult::Unknown;
                            };
                            if !da.is_finite() || db.is_nan() || db == 0.0 {
                                return EvalResult::False;
                            }
                            if db.is_infinite() {
                                Num::Int(BigInt::zero())
                            } else {
                                let Some(q) = f64_to_bigint_trunc(da / db) else {
                                    return EvalResult::Unknown;
                                };
                                Num::Int(q)
                            }
                        }
                        (a @ Num::Float(_), b) | (a, b @ Num::Float(_)) => {
                            let (Some(fa), Some(fb)) = (to_f32(&a), to_f32(&b)) else {
                                return EvalResult::Unknown;
                            };
                            if !fa.is_finite() || fb.is_nan() || fb == 0.0 {
                                return EvalResult::False;
                            }
                            if fb.is_infinite() {
                                Num::Int(BigInt::zero())
                            } else {
                                let Some(q) = f64_to_bigint_trunc(f64::from(fa / fb)) else {
                                    return EvalResult::Unknown;
                                };
                                Num::Int(q)
                            }
                        }
                    },
                    "mod" => match (na, nb) {
                        (Num::Int(x), Num::Int(y)) => {
                            if y.is_zero() {
                                return EvalResult::False;
                            }
                            Num::Int(x % y)
                        }
                        (
                            a @ (Num::Int(_) | Num::Decimal(_)),
                            b @ (Num::Int(_) | Num::Decimal(_)),
                        ) => {
                            let (Some(da), Some(db)) = (to_decimal(&a), to_decimal(&b)) else {
                                return EvalResult::Unknown;
                            };
                            match da.rem(&db) {
                                Ok(Some(r)) => Num::Decimal(r),
                                Ok(None) => return EvalResult::Unknown,
                                Err(()) => return EvalResult::False,
                            }
                        }
                        (a @ Num::Double(_), b) | (a, b @ Num::Double(_)) => {
                            let (Some(da), Some(db)) = (to_f64(&a), to_f64(&b)) else {
                                return EvalResult::Unknown;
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
                                return EvalResult::Unknown;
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
                    _ => return EvalResult::Unknown,
                };
                check_or_bind(args[0], num_literal(res))
            }
            "unaryPlus" | "unaryMinus" | "abs" | "ceiling" | "floor" | "round" => {
                if args.len() != 2 {
                    return EvalResult::Unknown;
                }
                let Some(a) = args[1] else {
                    return EvalResult::Defer;
                };
                let na = match parse_num(a) {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return EvalResult::False,
                    ParseNum::Unknown => return EvalResult::Unknown,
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
                            None => return EvalResult::Unknown,
                        },
                        Num::Float(f) => Num::Float(f.ceil()),
                        Num::Double(d) => Num::Double(d.ceil()),
                    },
                    "floor" => match na {
                        Num::Int(x) => Num::Int(x),
                        Num::Decimal(d) => match d.floor_int() {
                            Some(i) => Num::Decimal(Decimal::from_int(i)),
                            None => return EvalResult::Unknown,
                        },
                        Num::Float(f) => Num::Float(f.floor()),
                        Num::Double(d) => Num::Double(d.floor()),
                    },
                    "round" => match na {
                        Num::Int(x) => Num::Int(x),
                        Num::Decimal(d) => match d.round_half_pos_inf() {
                            Some(i) => Num::Decimal(Decimal::from_int(i)),
                            None => return EvalResult::Unknown,
                        },
                        Num::Float(f) => Num::Float(xpath_round_f32(f)),
                        Num::Double(d) => Num::Double(xpath_round_f64(d)),
                    },
                    _ => return EvalResult::Unknown,
                };
                check_or_bind(args[0], num_literal(res))
            }
            "stringEqualIgnoreCase"
            | "contains"
            | "containsIgnoreCase"
            | "startsWith"
            | "endsWith" => {
                if args.len() != 2 {
                    return EvalResult::Unknown;
                }
                let (Some(a), Some(b)) = (args[0], args[1]) else {
                    return EvalResult::Defer;
                };
                let sa = match parse_string(a) {
                    ParseStr::Ok(s) => s,
                    ParseStr::NotString => return EvalResult::False,
                    ParseStr::Unknown => return EvalResult::Unknown,
                };
                let sb = match parse_string(b) {
                    ParseStr::Ok(s) => s,
                    ParseStr::NotString => return EvalResult::False,
                    ParseStr::Unknown => return EvalResult::Unknown,
                };
                let holds = match local {
                    "stringEqualIgnoreCase" => sa.to_lowercase() == sb.to_lowercase(),
                    "contains" => sa.contains(&sb),
                    "containsIgnoreCase" => sa.to_lowercase().contains(&sb.to_lowercase()),
                    "startsWith" => sa.starts_with(&sb),
                    "endsWith" => sa.ends_with(&sb),
                    _ => return EvalResult::Unknown,
                };
                if holds {
                    EvalResult::True
                } else {
                    EvalResult::False
                }
            }
            "stringConcat" => {
                if args.len() < 2 {
                    return EvalResult::Unknown;
                }
                if args[1..].iter().any(Option::is_none) {
                    return EvalResult::Defer;
                }
                let mut out = String::new();
                for lit in args[1..].iter().flatten() {
                    let s = match parse_string(lit) {
                        ParseStr::Ok(s) => s,
                        ParseStr::NotString => return EvalResult::False,
                        ParseStr::Unknown => return EvalResult::Unknown,
                    };
                    out.push_str(&s);
                }
                check_or_bind(args[0], Literal::simple(out))
            }
            "stringLength" | "upperCase" | "lowerCase" | "normalizeSpace" => {
                if args.len() != 2 {
                    return EvalResult::Unknown;
                }
                let Some(a) = args[1] else {
                    return EvalResult::Defer;
                };
                let s = match parse_string(a) {
                    ParseStr::Ok(s) => s,
                    ParseStr::NotString => return EvalResult::False,
                    ParseStr::Unknown => return EvalResult::Unknown,
                };
                let lit = match local {
                    "stringLength" => {
                        Literal::typed(s.chars().count().to_string(), crate::vocab::XSD_INTEGER)
                    }
                    "upperCase" => Literal::simple(s.to_uppercase()),
                    "lowerCase" => Literal::simple(s.to_lowercase()),
                    "normalizeSpace" => Literal::simple(
                        s.split([' ', '\t', '\r', '\n'])
                            .filter(|part| !part.is_empty())
                            .collect::<Vec<_>>()
                            .join(" "),
                    ),
                    _ => return EvalResult::Unknown,
                };
                check_or_bind(args[0], lit)
            }
            "substring" => {
                if args.len() != 3 && args.len() != 4 {
                    return EvalResult::Unknown;
                }
                let (Some(s_lit), Some(start_lit)) = (args[1], args[2]) else {
                    return EvalResult::Defer;
                };
                let len_opt = if args.len() == 4 {
                    let Some(l) = args[3] else {
                        return EvalResult::Defer;
                    };
                    Some(l)
                } else {
                    None
                };
                let s = match parse_string(s_lit) {
                    ParseStr::Ok(s) => s,
                    ParseStr::NotString => return EvalResult::False,
                    ParseStr::Unknown => return EvalResult::Unknown,
                };
                let start_num = match parse_num(start_lit) {
                    ParseNum::Ok(n) => n,
                    ParseNum::NotNumeric => return EvalResult::False,
                    ParseNum::Unknown => return EvalResult::Unknown,
                };
                let Some(start_d) = to_f64(&start_num) else {
                    return EvalResult::Unknown;
                };
                let chars: Vec<char> = s.chars().collect();
                let n = chars.len();
                let start_r = xpath_round_f64(start_d);
                let sub = if let Some(len_lit) = len_opt {
                    let len_num = match parse_num(len_lit) {
                        ParseNum::Ok(n) => n,
                        ParseNum::NotNumeric => return EvalResult::False,
                        ParseNum::Unknown => return EvalResult::Unknown,
                    };
                    let Some(len_d) = to_f64(&len_num) else {
                        return EvalResult::Unknown;
                    };
                    let len_r = xpath_round_f64(len_d);
                    let end_r = start_r + len_r;
                    if start_r.is_nan() || len_r.is_nan() || end_r.is_nan() {
                        String::new()
                    } else {
                        // XPath fn:substring selects 1-based positions p with start_r <= p < start_r + len_r
                        let mut out = String::new();
                        for (idx, &ch) in chars.iter().enumerate() {
                            let p = (idx + 1) as f64;
                            if p >= start_r && p < end_r {
                                out.push(ch);
                            }
                        }
                        out
                    }
                } else if start_r.is_nan() {
                    String::new()
                } else {
                    let mut out = String::new();
                    for (idx, &ch) in chars.iter().enumerate() {
                        let p = (idx + 1) as f64;
                        if p >= start_r {
                            out.push(ch);
                        }
                    }
                    let _ = n;
                    out
                };
                check_or_bind(args[0], Literal::simple(sub))
            }
            "booleanNot" => {
                if args.len() != 2 {
                    return EvalResult::Unknown;
                }
                let Some(a) = args[1] else {
                    return EvalResult::Defer;
                };
                let b = match parse_bool(a) {
                    ParseBool::Ok(b) => b,
                    ParseBool::NotBool => return EvalResult::False,
                    ParseBool::Unknown => return EvalResult::Unknown,
                };
                check_or_bind(
                    args[0],
                    Literal::typed(if !b { "true" } else { "false" }, crate::vocab::XSD_BOOLEAN),
                )
            }
            _ => EvalResult::Unknown,
        }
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
        let Ok(val) = dtval::of_literal(lit) else {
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
            return Ok(Some(cache.borrow().ranges.contains(rid, val)));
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
        _var_is_first: bool,
        constant: &Literal,
    ) -> Option<DataRange> {
        let local = iri.strip_prefix(SWRLB)?;
        if !matches!(
            dtval::of_literal(constant).ok()?,
            DVal::Str(_) | DVal::Bool(_)
        ) {
            return None;
        }
        match local {
            "equal" => Some(R::OneOf(BTreeSet::from([constant.clone()]))),
            "notEqual" => Some(R::ComplementOf(Box::new(R::OneOf(BTreeSet::from([
                constant.clone(),
            ]))))),
            _ => None,
        }
    }
}

/// Metered `dtcheck::range::Ranges` + `Defs` cache owned by [`Facts`] for exact OWL 2
/// `DataRange` membership evaluation.
struct DataRangeCache<'m> {
    ranges: Ranges,
    defs: Defs,
    memo: FxHashMap<DataRange, Option<Rid>>,
    held: Held<'m>,
}

impl<'m> DataRangeCache<'m> {
    fn new(defs: Defs, meter: &'m Meter<'m>, limits: &Limits) -> Result<Self, Error> {
        let mut held = Held::new(meter);
        let base = defs.bytes().saturating_add(size_of::<Ranges>());
        held.grow(base, limits)?;
        Ok(Self {
            ranges: Ranges::new(),
            defs,
            memo: FxHashMap::default(),
            held,
        })
    }

    fn compile(&mut self, dr: &DataRange, s: &Scratch<'_>) -> Result<Option<Rid>, Error> {
        if let Some(&cached) = self.memo.get(dr) {
            return Ok(cached);
        }
        let before = self.ranges.bytes().saturating_add(self.defs.bytes());
        let stopped = || poll(s.limits).is_err();
        let mem_failed = Cell::new(false);
        let admit_fn = |extra: usize| -> bool {
            let live = s.meter.mark();
            if extra == 0 {
                return true;
            }
            if !s.meter.grow(extra) {
                mem_failed.set(true);
                return false;
            }
            s.meter.free(extra);
            let _ = live;
            true
        };
        let res = self
            .ranges
            .of_defined_bounded(dr, &mut self.defs, &stopped, &admit_fn);
        let after = self.ranges.bytes().saturating_add(self.defs.bytes());
        if after > before {
            self.held.grow(after - before, s.limits)?;
        }
        match res {
            Ok(rid) => {
                let entry_bytes = dtcheck::range::data_range_bytes(dr)
                    .saturating_add(size_of::<(DataRange, Option<Rid>)>() + 16);
                self.held.grow(entry_bytes, s.limits)?;
                self.memo.insert(dr.clone(), Some(rid));
                Ok(Some(rid))
            }
            Err(DtFail::Unsupported(_)) => {
                let entry_bytes = dtcheck::range::data_range_bytes(dr)
                    .saturating_add(size_of::<(DataRange, Option<Rid>)>() + 16);
                self.held.grow(entry_bytes, s.limits)?;
                self.memo.insert(dr.clone(), None);
                Ok(None)
            }
            Err(DtFail::Stopped) => {
                poll(s.limits)?;
                Ok(None)
            }
            Err(DtFail::Memory) => {
                let _ = mem_failed.get();
                Err(Error::Memory {
                    limit: s.limits.max_memory.unwrap_or(usize::MAX),
                    used: s.meter.mark(),
                })
            }
        }
    }
}

// ------------------------------------------------------------------ rule classification ------

fn rule_is_supported(rule: &DlSafeRule) -> bool {
    if !rule.is_dl_safe() {
        return false;
    }
    for atom in &rule.body {
        if let SwrlAtom::BuiltInAtom(bi, args) = atom
            && !builtins::is_supported(bi.as_str(), args.len())
        {
            return false;
        }
    }
    true
}

fn rule_has_ind_var(rule: &DlSafeRule) -> bool {
    let has = |a: &SwrlIArg| matches!(a, SwrlIArg::Variable(_));
    rule.body
        .iter()
        .chain(rule.head.iter())
        .any(|atom| match atom {
            SwrlAtom::ClassAtom(_, a) | SwrlAtom::DataPropertyAtom(_, a, _) => has(a),
            SwrlAtom::ObjectPropertyAtom(_, a, b)
            | SwrlAtom::SameIndividualAtom(a, b)
            | SwrlAtom::DifferentIndividualsAtom(a, b) => has(a) || has(b),
            SwrlAtom::DataRangeAtom(..) | SwrlAtom::BuiltInAtom(..) => false,
        })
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
    if let Some(inds) = guard {
        let bytes = inds.iter().fold(
            dl_reduce::btree_set_bytes::<Individual>(inds.len()),
            |sum, ind| sum.saturating_add(ind.as_str().len()),
        );
        guard_held.grow(bytes, s.limits)?;
    }
    let guard_ce =
        guard.map(|inds| C::ObjectOneOf(inds.iter().cloned().map(Individual::Named).collect()));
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
            let (var, ce) = match atom {
                SwrlAtom::ClassAtom(ce, SwrlIArg::Variable(v)) => {
                    body_held.grow(dl_reduce::ce_retained_bytes(ce), s.limits)?;
                    (v, ce.clone())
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
            let ce = match darg {
                SwrlDArg::Literal(lit) => {
                    body_held.grow(data_value_heap(dp, lit), s.limits)?;
                    C::DataHasValue(dp.clone(), lit.clone())
                }
                SwrlDArg::Variable(dv) => {
                    let rs = data_ranges.get(dv.as_str()).map_or(&[][..], Vec::as_slice);
                    let dr = rollup_data_range(rs, &mut body_held, s)?;
                    body_held.grow(size_of::<DataProperty>() + dp.as_str().len(), s.limits)?;
                    C::DataSomeValuesFrom(vec![dp.clone()], dr)
                }
            };
            rollup_push(&mut class_atoms, a, ce, &mut body_held, s)?;
        }
        drop((data_ranges, data_held));

        for head_atom in &rule.head {
            let before = held.bytes;
            let (root_var, rhs) = match head_atom {
                SwrlAtom::ClassAtom(ce, SwrlIArg::Variable(v)) => {
                    held.grow(dl_reduce::ce_retained_bytes(ce), s.limits)?;
                    (v.as_str(), ce.clone())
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
            let mut lhs = rollup_tree(
                root_var,
                &class_atoms,
                &edges,
                &mut visited,
                &mut visited_held,
                &mut held,
                s,
            )?;
            drop((visited, visited_held));
            if let Some(g) = &guard_ce {
                held.grow(dl_reduce::ce_retained_bytes(g), s.limits)?;
                let mut parts_held = Held::new(s.meter);
                parts_held.grow(2 * size_of::<C>(), s.limits)?;
                lhs = rollup_intersection(vec![g.clone(), lhs], &mut held, s)?;
            }
            let ax = K::SubClassOf(lhs, rhs);
            let kept = before.saturating_add(dl_reduce::axiom_retained_heap_bytes(&ax));
            held.trim_to(kept);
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

fn rollup_data_range(parts: &[&R], held: &mut Held<'_>, s: &Scratch<'_>) -> Result<R, Error> {
    let before = held.bytes;
    let mut entries = 0usize;
    let mut bytes = parts.len().saturating_mul(size_of::<R>());
    for &part in parts {
        entries = entries.saturating_add(match part {
            R::IntersectionOf(rs) => rs.len(),
            _ => 1,
        });
        bytes = bytes.saturating_add(dl_reduce::dr_retained_bytes(part));
    }
    held.grow(
        bytes.saturating_add(
            dl_reduce::btree_set_bytes::<R>(entries).max(crate::vocab::RDFS_LITERAL.len()),
        ),
        s.limits,
    )?;
    let range = intersect_drs(parts.iter().map(|&r| r.clone()).collect());
    held.trim_to(before.saturating_add(dl_reduce::dr_retained_bytes(&range)));
    Ok(range)
}

fn rollup_intersection(parts: Vec<C>, held: &mut Held<'_>, s: &Scratch<'_>) -> Result<C, Error> {
    let entries = parts.iter().fold(0usize, |n, part| {
        n.saturating_add(match part {
            C::ObjectIntersectionOf(cs) => cs.len(),
            _ => 1,
        })
    });
    held.grow(
        dl_reduce::btree_set_bytes::<C>(entries).max(crate::vocab::OWL_THING.len()),
        s.limits,
    )?;
    Ok(intersect_ces(parts))
}

fn rollup_tree<'a>(
    node: &'a str,
    class_atoms: &BTreeMap<&'a str, Vec<C>>,
    edges: &BTreeMap<&'a str, Vec<(ObjectPropertyExpression, &'a str)>>,
    visited: &mut BTreeSet<&'a str>,
    visited_held: &mut Held<'_>,
    held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<C, Error> {
    visited_held.grow(dl_reduce::btree_set_bytes::<&str>(1), s.limits)?;
    visited.insert(node);
    let mut parts_held = Held::new(s.meter);
    let mut parts = Vec::new();
    for ce in class_atoms.get(node).into_iter().flatten() {
        held.grow(dl_reduce::ce_retained_bytes(ce), s.limits)?;
        parts_held.push(&mut parts, ce.clone(), s.limits)?;
    }
    for (prop, next) in edges.get(node).into_iter().flatten() {
        if !visited.contains(next) {
            let child = rollup_tree(next, class_atoms, edges, visited, visited_held, held, s)?;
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
    rollup_intersection(parts, held, s)
}

// ------------------------------------------------------------------ Stage 3: entailed ABox facts ------

fn literal_bytes(l: &Literal) -> usize {
    size_of::<Literal>() + l.value().len() + l.datatype().len() + l.language().map_or(0, str::len)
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
                if *u == a && builtins::owl_literal_eq(l, lit) == Some(true) {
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

        let data_ranges = RefCell::new(DataRangeCache::new(Defs::new(def_map), s.meter, s.limits)?);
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

#[derive(Clone)]
struct Binding<'a> {
    ind: BTreeMap<&'a str, usize>,
    data: BTreeMap<&'a str, Literal>,
}

fn resolve_iarg<'a>(
    arg: &'a SwrlIArg,
    binding: &Binding<'a>,
    facts: &Facts<'_, '_>,
) -> Option<usize> {
    match arg {
        SwrlIArg::Variable(v) => binding.ind.get(v.as_str()).copied(),
        SwrlIArg::Individual(Individual::Named(n)) => facts.ind_idx.get(n.as_str()).copied(),
        SwrlIArg::Individual(Individual::Anonymous(_)) => None,
    }
}

fn resolve_darg<'a>(arg: &'a SwrlDArg, binding: &'a Binding<'a>) -> Option<&'a Literal> {
    match arg {
        SwrlDArg::Variable(v) => binding.data.get(v.as_str()),
        SwrlDArg::Literal(l) => Some(l),
    }
}

/// Evaluates `rule` over `facts` via selectivity-ordered backtracking join, appending
/// entailed ground head axioms into `out` up to `max_out` total entries.
fn eval_rule_forward(
    rule: &DlSafeRule,
    facts: &Facts<'_, '_>,
    s: &Scratch<'_>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    max_out: usize,
) -> Result<bool, Error> {
    let mut binding = Binding {
        ind: BTreeMap::new(),
        data: BTreeMap::new(),
    };
    let mut remaining: Vec<usize> = (0..rule.body.len()).collect();
    // Pre-check ground atoms first for instant pruning.
    fc_join(
        rule,
        &mut remaining,
        &mut binding,
        facts,
        s,
        out,
        out_held,
        max_out,
    )
}

fn atom_priority(atom: &SwrlAtom, binding: &Binding<'_>, facts: &Facts<'_, '_>) -> (u8, usize) {
    let i_bound = |a: &SwrlIArg| match a {
        SwrlIArg::Variable(v) => binding.ind.contains_key(v.as_str()),
        SwrlIArg::Individual(_) => true,
    };
    let d_bound = |a: &SwrlDArg| match a {
        SwrlDArg::Variable(v) => binding.data.contains_key(v.as_str()),
        SwrlDArg::Literal(_) => true,
    };
    match atom {
        SwrlAtom::ClassAtom(_, a) if i_bound(a) => (0, 0),
        SwrlAtom::ObjectPropertyAtom(_, a, b) if i_bound(a) && i_bound(b) => (0, 1),
        SwrlAtom::DataPropertyAtom(_, a, b) if i_bound(a) && d_bound(b) => (0, 2),
        SwrlAtom::SameIndividualAtom(a, b) | SwrlAtom::DifferentIndividualsAtom(a, b)
            if i_bound(a) && i_bound(b) =>
        {
            (0, 3)
        }
        SwrlAtom::DataRangeAtom(_, a) if d_bound(a) => (0, 4),
        SwrlAtom::BuiltInAtom(_, args) if args.iter().all(d_bound) => (0, 5),
        // Built-in whose inputs (args[1..]) are all bound can bind args[0] uniquely!
        SwrlAtom::BuiltInAtom(bi, args)
            if args.len() >= 2
                && !d_bound(&args[0])
                && args[1..].iter().all(d_bound)
                && builtins::binds_first(bi.as_str()) =>
        {
            (1, 0)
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
        SwrlAtom::DataRangeAtom(..) | SwrlAtom::BuiltInAtom(..) => (7, usize::MAX),
    }
}

#[allow(clippy::too_many_arguments)]
fn fc_join<'a>(
    rule: &'a DlSafeRule,
    remaining: &mut Vec<usize>,
    binding: &mut Binding<'a>,
    facts: &Facts<'_, '_>,
    s: &Scratch<'_>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    max_out: usize,
) -> Result<bool, Error> {
    if !s.spend(1)? || out.len() >= max_out {
        return Ok(false);
    }
    if remaining.is_empty() {
        return emit_head(rule, binding, facts, s, out, out_held, max_out);
    }
    // Pick most selective remaining atom.
    let mut best_pos = 0;
    let mut best_key = atom_priority(&rule.body[remaining[0]], binding, facts);
    for (pos, &idx) in remaining.iter().enumerate().skip(1) {
        let key = atom_priority(&rule.body[idx], binding, facts);
        if key < best_key {
            best_key = key;
            best_pos = pos;
        }
    }
    let atom_idx = remaining.swap_remove(best_pos);
    let atom = &rule.body[atom_idx];
    let ok = match atom {
        SwrlAtom::ClassAtom(ce, arg) => {
            if let Some(ia) = resolve_iarg(arg, binding, facts) {
                match facts.has_class_expr(ia, ce, s)? {
                    Some(true) => {
                        fc_join(rule, remaining, binding, facts, s, out, out_held, max_out)?
                    }
                    Some(false) => true,
                    None => false,
                }
            } else if let SwrlIArg::Variable(v) = arg {
                let mut ok = true;
                for ia in 0..facts.inds.len() {
                    if !s.spend(1)? {
                        ok = false;
                        break;
                    }
                    match facts.has_class_expr(ia, ce, s)? {
                        Some(true) => {
                            binding.ind.insert(v.as_str(), ia);
                            ok = fc_join(
                                rule, remaining, binding, facts, s, out, out_held, max_out,
                            )?;
                            binding.ind.remove(v.as_str());
                            if !ok {
                                break;
                            }
                        }
                        Some(false) => {}
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                ok
            } else {
                true
            }
        }
        SwrlAtom::ObjectPropertyAtom(p, a1, a2) => {
            let r1 = resolve_iarg(a1, binding, facts);
            let r2 = resolve_iarg(a2, binding, facts);
            match (r1, r2) {
                (Some(i1), Some(i2)) => {
                    if facts.has_obj_edge(p, i1, i2) {
                        fc_join(rule, remaining, binding, facts, s, out, out_held, max_out)?
                    } else {
                        true
                    }
                }
                (Some(i1), None) => {
                    let SwrlIArg::Variable(v2) = a2 else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    match p {
                        ObjectPropertyExpression::Property(op) => {
                            if let Some(edges) = facts.obj_edges.get(op.as_str()) {
                                let start = edges.partition_point(|&(u, _)| u < i1);
                                for &(u, i2) in &edges[start..] {
                                    if u != i1 {
                                        break;
                                    }
                                    if !s.spend(1)? {
                                        ok = false;
                                        break;
                                    }
                                    binding.ind.insert(v2.as_str(), i2);
                                    ok = fc_join(
                                        rule, remaining, binding, facts, s, out, out_held, max_out,
                                    )?;
                                    binding.ind.remove(v2.as_str());
                                    if !ok {
                                        break;
                                    }
                                }
                            }
                        }
                        ObjectPropertyExpression::InverseOf(op) => {
                            if let Some(edges) = facts.obj_edges.get(op.as_str()) {
                                for &(i2, v) in edges {
                                    if !s.spend(1)? {
                                        ok = false;
                                        break;
                                    }
                                    if v == i1 {
                                        binding.ind.insert(v2.as_str(), i2);
                                        ok = fc_join(
                                            rule, remaining, binding, facts, s, out, out_held,
                                            max_out,
                                        )?;
                                        binding.ind.remove(v2.as_str());
                                        if !ok {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ok
                }
                (None, Some(i2)) => {
                    let SwrlIArg::Variable(v1) = a1 else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    match p {
                        ObjectPropertyExpression::Property(op) => {
                            if let Some(edges) = facts.obj_edges.get(op.as_str()) {
                                for &(i1, v) in edges {
                                    if !s.spend(1)? {
                                        ok = false;
                                        break;
                                    }
                                    if v == i2 {
                                        binding.ind.insert(v1.as_str(), i1);
                                        ok = fc_join(
                                            rule, remaining, binding, facts, s, out, out_held,
                                            max_out,
                                        )?;
                                        binding.ind.remove(v1.as_str());
                                        if !ok {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        ObjectPropertyExpression::InverseOf(op) => {
                            if let Some(edges) = facts.obj_edges.get(op.as_str()) {
                                let start = edges.partition_point(|&(u, _)| u < i2);
                                for &(u, i1) in &edges[start..] {
                                    if u != i2 {
                                        break;
                                    }
                                    if !s.spend(1)? {
                                        ok = false;
                                        break;
                                    }
                                    binding.ind.insert(v1.as_str(), i1);
                                    ok = fc_join(
                                        rule, remaining, binding, facts, s, out, out_held, max_out,
                                    )?;
                                    binding.ind.remove(v1.as_str());
                                    if !ok {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    ok
                }
                (None, None) => {
                    let (SwrlIArg::Variable(v1), SwrlIArg::Variable(v2)) = (a1, a2) else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    if let Some(edges) = facts.obj_edges.get(p.named().as_str()) {
                        let inv = matches!(p, ObjectPropertyExpression::InverseOf(_));
                        for &(a, b) in edges {
                            if !s.spend(1)? {
                                ok = false;
                                break;
                            }
                            let (i1, i2) = if inv { (b, a) } else { (a, b) };
                            if v1 == v2 && i1 != i2 {
                                continue;
                            }
                            binding.ind.insert(v1.as_str(), i1);
                            binding.ind.insert(v2.as_str(), i2);
                            ok = fc_join(
                                rule, remaining, binding, facts, s, out, out_held, max_out,
                            )?;
                            binding.ind.remove(v1.as_str());
                            binding.ind.remove(v2.as_str());
                            if !ok {
                                break;
                            }
                        }
                    }
                    ok
                }
            }
        }
        SwrlAtom::DataPropertyAtom(dp, a1, a2) => {
            let r1 = resolve_iarg(a1, binding, facts);
            let r2 = resolve_darg(a2, binding).cloned();
            match (r1, r2) {
                (Some(i1), Some(lit)) => match facts.has_data_edge(dp.as_str(), i1, &lit, s)? {
                    Some(true) => {
                        fc_join(rule, remaining, binding, facts, s, out, out_held, max_out)?
                    }
                    Some(false) => true,
                    None => false,
                },
                (Some(i1), None) => {
                    let SwrlDArg::Variable(v2) = a2 else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    if let Some(edges) = facts.data_edges.get(dp.as_str()) {
                        for (u, lit) in edges {
                            if !s.spend(1)? {
                                ok = false;
                                break;
                            }
                            if *u == i1 {
                                binding.data.insert(v2.as_str(), lit.clone());
                                ok = fc_join(
                                    rule, remaining, binding, facts, s, out, out_held, max_out,
                                )?;
                                binding.data.remove(v2.as_str());
                                if !ok {
                                    break;
                                }
                            }
                        }
                    }
                    ok
                }
                (None, Some(lit)) => {
                    let SwrlIArg::Variable(v1) = a1 else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    if let Some(edges) = facts.data_edges.get(dp.as_str()) {
                        for (u, l) in edges {
                            if !s.spend(1)? {
                                ok = false;
                                break;
                            }
                            if builtins::owl_literal_eq(l, &lit) == Some(true) {
                                binding.ind.insert(v1.as_str(), *u);
                                ok = fc_join(
                                    rule, remaining, binding, facts, s, out, out_held, max_out,
                                )?;
                                binding.ind.remove(v1.as_str());
                                if !ok {
                                    break;
                                }
                            }
                        }
                    }
                    ok
                }
                (None, None) => {
                    let (SwrlIArg::Variable(v1), SwrlDArg::Variable(v2)) = (a1, a2) else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    if let Some(edges) = facts.data_edges.get(dp.as_str()) {
                        for (u, lit) in edges {
                            if !s.spend(1)? {
                                ok = false;
                                break;
                            }
                            binding.ind.insert(v1.as_str(), *u);
                            binding.data.insert(v2.as_str(), lit.clone());
                            ok = fc_join(
                                rule, remaining, binding, facts, s, out, out_held, max_out,
                            )?;
                            binding.ind.remove(v1.as_str());
                            binding.data.remove(v2.as_str());
                            if !ok {
                                break;
                            }
                        }
                    }
                    ok
                }
            }
        }
        SwrlAtom::SameIndividualAtom(a1, a2) => {
            let r1 = resolve_iarg(a1, binding, facts);
            let r2 = resolve_iarg(a2, binding, facts);
            match (r1, r2) {
                (Some(i1), Some(i2)) => {
                    if facts.same(i1, i2) {
                        fc_join(rule, remaining, binding, facts, s, out, out_held, max_out)?
                    } else {
                        true
                    }
                }
                (Some(i1), None) => {
                    let SwrlIArg::Variable(v2) = a2 else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    for i2 in 0..facts.inds.len() {
                        if !s.spend(1)? {
                            ok = false;
                            break;
                        }
                        if facts.same(i1, i2) {
                            binding.ind.insert(v2.as_str(), i2);
                            ok = fc_join(
                                rule, remaining, binding, facts, s, out, out_held, max_out,
                            )?;
                            binding.ind.remove(v2.as_str());
                            if !ok {
                                break;
                            }
                        }
                    }
                    ok
                }
                (None, Some(i2)) => {
                    let SwrlIArg::Variable(v1) = a1 else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    for i1 in 0..facts.inds.len() {
                        if !s.spend(1)? {
                            ok = false;
                            break;
                        }
                        if facts.same(i1, i2) {
                            binding.ind.insert(v1.as_str(), i1);
                            ok = fc_join(
                                rule, remaining, binding, facts, s, out, out_held, max_out,
                            )?;
                            binding.ind.remove(v1.as_str());
                            if !ok {
                                break;
                            }
                        }
                    }
                    ok
                }
                (None, None) => {
                    let (SwrlIArg::Variable(v1), SwrlIArg::Variable(v2)) = (a1, a2) else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    for i1 in 0..facts.inds.len() {
                        for i2 in 0..facts.inds.len() {
                            if !s.spend(1)? {
                                ok = false;
                                break;
                            }
                            if v1 == v2 && i1 != i2 {
                                continue;
                            }
                            if facts.same(i1, i2) {
                                binding.ind.insert(v1.as_str(), i1);
                                binding.ind.insert(v2.as_str(), i2);
                                ok = fc_join(
                                    rule, remaining, binding, facts, s, out, out_held, max_out,
                                )?;
                                binding.ind.remove(v1.as_str());
                                binding.ind.remove(v2.as_str());
                                if !ok {
                                    break;
                                }
                            }
                        }
                        if !ok {
                            break;
                        }
                    }
                    ok
                }
            }
        }
        SwrlAtom::DifferentIndividualsAtom(a1, a2) => {
            let r1 = resolve_iarg(a1, binding, facts);
            let r2 = resolve_iarg(a2, binding, facts);
            match (r1, r2) {
                (Some(i1), Some(i2)) => match facts.diff(i1, i2, s)? {
                    Some(true) => {
                        fc_join(rule, remaining, binding, facts, s, out, out_held, max_out)?
                    }
                    Some(false) => true,
                    None => false,
                },
                (Some(i1), None) => {
                    let SwrlIArg::Variable(v2) = a2 else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    for i2 in 0..facts.inds.len() {
                        if !s.spend(1)? {
                            ok = false;
                            break;
                        }
                        match facts.diff(i1, i2, s)? {
                            Some(true) => {
                                binding.ind.insert(v2.as_str(), i2);
                                ok = fc_join(
                                    rule, remaining, binding, facts, s, out, out_held, max_out,
                                )?;
                                binding.ind.remove(v2.as_str());
                                if !ok {
                                    break;
                                }
                            }
                            Some(false) => {}
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    ok
                }
                (None, Some(i2)) => {
                    let SwrlIArg::Variable(v1) = a1 else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    for i1 in 0..facts.inds.len() {
                        if !s.spend(1)? {
                            ok = false;
                            break;
                        }
                        match facts.diff(i1, i2, s)? {
                            Some(true) => {
                                binding.ind.insert(v1.as_str(), i1);
                                ok = fc_join(
                                    rule, remaining, binding, facts, s, out, out_held, max_out,
                                )?;
                                binding.ind.remove(v1.as_str());
                                if !ok {
                                    break;
                                }
                            }
                            Some(false) => {}
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    ok
                }
                (None, None) => {
                    let (SwrlIArg::Variable(v1), SwrlIArg::Variable(v2)) = (a1, a2) else {
                        remaining.push(atom_idx);
                        return Ok(true);
                    };
                    let mut ok = true;
                    for i1 in 0..facts.inds.len() {
                        for i2 in 0..facts.inds.len() {
                            if !s.spend(1)? {
                                ok = false;
                                break;
                            }
                            if v1 == v2 {
                                continue;
                            }
                            match facts.diff(i1, i2, s)? {
                                Some(true) => {
                                    binding.ind.insert(v1.as_str(), i1);
                                    binding.ind.insert(v2.as_str(), i2);
                                    ok = fc_join(
                                        rule, remaining, binding, facts, s, out, out_held, max_out,
                                    )?;
                                    binding.ind.remove(v1.as_str());
                                    binding.ind.remove(v2.as_str());
                                    if !ok {
                                        break;
                                    }
                                }
                                Some(false) => {}
                                None => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if !ok {
                            break;
                        }
                    }
                    ok
                }
            }
        }
        SwrlAtom::DataRangeAtom(dr, arg) => {
            if let Some(lit) = resolve_darg(arg, binding) {
                if facts.eval_data_range(dr, lit, s)? == Some(true) {
                    fc_join(rule, remaining, binding, facts, s, out, out_held, max_out)?
                } else {
                    true
                }
            } else {
                // Unbound data variable cannot be enumerated safely in forward chaining.
                true
            }
        }
        SwrlAtom::BuiltInAtom(bi, args) => {
            let resolved: Vec<Option<Literal>> = args
                .iter()
                .map(|a| resolve_darg(a, binding).cloned())
                .collect();
            let refs: Vec<Option<&Literal>> = resolved.iter().map(Option::as_ref).collect();
            match builtins::eval(bi.as_str(), &refs) {
                builtins::EvalResult::True => {
                    fc_join(rule, remaining, binding, facts, s, out, out_held, max_out)?
                }
                builtins::EvalResult::False
                | builtins::EvalResult::Defer
                | builtins::EvalResult::Unknown => true,
                builtins::EvalResult::BindFirst(val) => {
                    if let Some(SwrlDArg::Variable(v0)) = args.first() {
                        binding.data.insert(v0.as_str(), val);
                        let ok =
                            fc_join(rule, remaining, binding, facts, s, out, out_held, max_out)?;
                        binding.data.remove(v0.as_str());
                        ok
                    } else {
                        true
                    }
                }
            }
        }
    };
    remaining.push(atom_idx);
    Ok(ok)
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
        if out.len() >= max_out {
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
                let (Some(i1), Some(lit)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_darg(a2, binding).cloned(),
                ) else {
                    continue;
                };
                match facts.has_data_edge(dp.as_str(), i1, &lit, s)? {
                    Some(true) => {}
                    Some(false) => {
                        let ax = K::DataPropertyAssertion(
                            dp.clone(),
                            Individual::Named(facts.inds[i1].clone()),
                            lit,
                        );
                        out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
                        out_held.push(out, ax, s.limits)?;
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
    GroundBuiltIn(&'a Iri, Vec<Literal>),
}

/// Folds unary data variables in `rule.body` into exact OWL `DataSomeValuesFrom` atoms.
/// Returns `None` if the rule contains multi-variable data joins or data variables in the head
/// that cannot be folded without functional grounding.
fn fold_unary_data_vars<'a>(rule: &'a DlSafeRule) -> Option<Vec<FoldedBodyAtom<'a>>> {
    // Reject data variables in the head (those require functional grounding instead).
    for atom in &rule.head {
        match atom {
            SwrlAtom::DataPropertyAtom(_, _, SwrlDArg::Variable(_))
            | SwrlAtom::DataRangeAtom(_, SwrlDArg::Variable(_))
            | SwrlAtom::BuiltInAtom(..) => return None,
            _ => {}
        }
    }
    // Count how many DataPropertyAtoms introduce each data variable.
    let mut dp_source: BTreeMap<&'a str, (&'a DataProperty, &'a SwrlIArg)> = BTreeMap::new();
    let mut extra_ranges: BTreeMap<&'a str, Vec<DataRange>> = BTreeMap::new();
    let mut out = Vec::new();
    for atom in &rule.body {
        match atom {
            SwrlAtom::DataPropertyAtom(dp, iarg, SwrlDArg::Variable(dv)) => {
                // If the same data variable appears in two DataPropertyAtoms, cannot fold as unary.
                if dp_source.insert(dv.as_str(), (dp, iarg)).is_some() {
                    return None;
                }
            }
            SwrlAtom::DataPropertyAtom(dp, iarg, SwrlDArg::Literal(lit)) => {
                out.push(FoldedBodyAtom::DataVal(dp, iarg, lit));
            }
            SwrlAtom::DataRangeAtom(dr, SwrlDArg::Variable(dv)) => {
                extra_ranges
                    .entry(dv.as_str())
                    .or_default()
                    .push(dr.clone());
            }
            SwrlAtom::DataRangeAtom(dr, SwrlDArg::Literal(lit)) => {
                out.push(FoldedBodyAtom::GroundDataRange(dr, lit));
            }
            SwrlAtom::BuiltInAtom(bi, args) => {
                let mut var_pos: Option<(usize, &'a str)> = None;
                let mut var_count = 0usize;
                for (idx, a) in args.iter().enumerate() {
                    if let SwrlDArg::Variable(v) = a {
                        var_count += 1;
                        var_pos = Some((idx, v.as_str()));
                    }
                }
                if var_count == 0 {
                    let lits: Vec<Literal> = args
                        .iter()
                        .filter_map(|a| match a {
                            SwrlDArg::Literal(l) => Some(l.clone()),
                            _ => None,
                        })
                        .collect();
                    out.push(FoldedBodyAtom::GroundBuiltIn(bi, lits));
                } else if var_count == 1 && args.len() == 2 {
                    let (vidx, vname) = var_pos?;
                    let other_lit = match &args[1 - vidx] {
                        SwrlDArg::Literal(l) => l,
                        _ => return None,
                    };
                    let dr = builtins::unary_to_data_range(bi.as_str(), vidx == 0, other_lit)?;
                    extra_ranges.entry(vname).or_default().push(dr);
                } else {
                    return None;
                }
            }
            SwrlAtom::ClassAtom(ce, a) => out.push(FoldedBodyAtom::Class(ce, a)),
            SwrlAtom::ObjectPropertyAtom(p, a, b) => out.push(FoldedBodyAtom::ObjProp(p, a, b)),
            SwrlAtom::SameIndividualAtom(a, b) => out.push(FoldedBodyAtom::Same(a, b)),
            SwrlAtom::DifferentIndividualsAtom(a, b) => out.push(FoldedBodyAtom::Diff(a, b)),
        }
    }
    // Every data variable mentioned in extra_ranges must have a DataPropertyAtom source.
    for dv in extra_ranges.keys() {
        if !dp_source.contains_key(dv) {
            return None;
        }
    }
    for (dv, (dp, iarg)) in dp_source {
        let dr = match extra_ranges.remove(dv) {
            Some(rs) => intersect_drs(rs),
            None => R::Datatype(Datatype::literal()),
        };
        out.push(FoldedBodyAtom::DataExists(dp.clone(), iarg, dr));
    }
    Some(out)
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

type IndividualDomains<'m> = (Vec<Vec<usize>>, Held<'m>);

/// Computes sound candidate named-individual domains for each individual variable of `rule`.
fn candidate_domains<'a, 'm>(
    vars: &[&'a str],
    body: &[FoldedBodyAtom<'a>],
    facts: &Facts<'_, '_>,
    s: &Scratch<'m>,
) -> Result<Option<IndividualDomains<'m>>, Error> {
    let (mut doms, held) = all_domains(vars.len(), facts.inds.len(), s)?;
    let var_pos: FxHashMap<&str, usize> = vars.iter().enumerate().map(|(i, &v)| (v, i)).collect();

    fn filter_by_class(
        doms: &mut [Vec<usize>],
        var_pos: &FxHashMap<&str, usize>,
        facts: &Facts<'_, '_>,
        v: &str,
        cls_iri: &str,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        let Some(&idx) = var_pos.get(v) else {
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
                if !filter_by_class(&mut doms, &var_pos, facts, v.as_str(), c.as_str(), s)? {
                    return Ok(None);
                }
            }
            FoldedBodyAtom::Class(C::ObjectOneOf(is), SwrlIArg::Variable(v)) => {
                if let Some(&idx) = var_pos.get(v.as_str()) {
                    let members: Vec<usize> = is
                        .iter()
                        .filter_map(|i| match i {
                            Individual::Named(ni) => facts.ind_idx.get(ni.as_str()).copied(),
                            _ => None,
                        })
                        .collect();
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
                        if !filter_by_class(&mut doms, &var_pos, facts, v.as_str(), d, s)? {
                            return Ok(None);
                        }
                    }
                }
                if let SwrlIArg::Variable(v) = a2
                    && let Some(rs) = facts.op_ranges.get(op.as_str())
                {
                    for r in rs {
                        if !filter_by_class(&mut doms, &var_pos, facts, v.as_str(), r, s)? {
                            return Ok(None);
                        }
                    }
                }
            }
            FoldedBodyAtom::DataVal(dp, SwrlIArg::Variable(v), _) => {
                if let Some(ds) = facts.dp_domains.get(dp.as_str()) {
                    for d in ds {
                        if !filter_by_class(&mut doms, &var_pos, facts, v.as_str(), d, s)? {
                            return Ok(None);
                        }
                    }
                }
            }
            FoldedBodyAtom::DataExists(dp, SwrlIArg::Variable(v), _) => {
                if let Some(ds) = facts.dp_domains.get(dp.as_str()) {
                    for d in ds {
                        if !filter_by_class(&mut doms, &var_pos, facts, v.as_str(), d, s)? {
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
                if let (Some(&idx), Some(&target)) =
                    (var_pos.get(v.as_str()), facts.ind_idx.get(ni.as_str()))
                {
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
) -> Result<IndividualDomains<'m>, Error> {
    let mut held = Held::new(s.meter);
    let per_var =
        size_of::<Vec<usize>>().saturating_add(individuals.saturating_mul(size_of::<usize>()));
    held.grow(vars.saturating_mul(per_var), s.limits)?;
    let domains = (0..vars).map(|_| (0..individuals).collect()).collect();
    Ok((domains, held))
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
    let mut aux_links: BTreeSet<(usize, usize)> = BTreeSet::new();

    for rule in rules {
        // First check if rule can be folded via unary data variables (exact for all open-world models).
        let Some(folded_body) = fold_unary_data_vars(rule) else {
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

        // Collect distinct individual variables in deterministic order.
        let mut var_set: BTreeSet<&str> = BTreeSet::new();
        for atom in &folded_body {
            match atom {
                FoldedBodyAtom::Class(_, SwrlIArg::Variable(v))
                | FoldedBodyAtom::DataVal(_, SwrlIArg::Variable(v), _)
                | FoldedBodyAtom::DataExists(_, SwrlIArg::Variable(v), _) => {
                    var_set.insert(v.as_str());
                }
                FoldedBodyAtom::ObjProp(_, a, b)
                | FoldedBodyAtom::Same(a, b)
                | FoldedBodyAtom::Diff(a, b) => {
                    if let SwrlIArg::Variable(v) = a {
                        var_set.insert(v.as_str());
                    }
                    if let SwrlIArg::Variable(v) = b {
                        var_set.insert(v.as_str());
                    }
                }
                _ => {}
            }
        }
        let vars: Vec<&str> = var_set.into_iter().collect();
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

        let mut assign: Vec<usize> = vec![0; vars.len()];
        let mut binding = Binding {
            ind: BTreeMap::new(),
            data: BTreeMap::new(),
        };
        if !enumerate_groundings(
            0,
            &vars,
            &doms,
            &mut assign,
            &mut binding,
            &folded_body,
            &rule.head,
            facts,
            aux,
            &mut aux_links,
            &mut out,
            &mut out_held,
            s,
        )? {
            return Ok(None);
        }
    }

    // Prepend deduplicated auxiliary link assertions.
    let aux_ope = ObjectPropertyExpression::Property(aux.clone());
    let mut final_axioms: Vec<K> = Vec::new();
    let mut final_held = Held::new(s.meter);
    for (h, b) in aux_links {
        let ax = K::ObjectPropertyAssertion(
            aux_ope.clone(),
            Individual::Named(facts.inds[h].clone()),
            Individual::Named(facts.inds[b].clone()),
        );
        final_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
        final_held.push(&mut final_axioms, ax, s.limits)?;
    }
    for ax in out {
        final_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
        final_held.push(&mut final_axioms, ax, s.limits)?;
    }
    drop(out_held);
    Ok(Some((final_axioms, final_held)))
}

#[allow(clippy::too_many_arguments)]
fn enumerate_groundings<'a>(
    depth: usize,
    vars: &[&'a str],
    doms: &[Vec<usize>],
    assign: &mut [usize],
    binding: &mut Binding<'a>,
    body: &[FoldedBodyAtom<'a>],
    head: &[SwrlAtom],
    facts: &Facts<'_, '_>,
    aux: &ObjectProperty,
    aux_links: &mut BTreeSet<(usize, usize)>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if !s.spend(1)? || out.len() >= MAX_GROUND_CLAUSES {
        return Ok(false);
    }
    if depth == vars.len() {
        return emit_ground_clause(body, head, binding, facts, aux, aux_links, out, out_held, s);
    }
    for &cand in &doms[depth] {
        assign[depth] = cand;
        binding.ind.insert(vars[depth], cand);
        if !enumerate_groundings(
            depth + 1,
            vars,
            doms,
            assign,
            binding,
            body,
            head,
            facts,
            aux,
            aux_links,
            out,
            out_held,
            s,
        )? {
            return Ok(false);
        }
    }
    binding.ind.remove(vars[depth]);
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn emit_ground_clause<'a>(
    body: &[FoldedBodyAtom<'a>],
    head: &[SwrlAtom],
    binding: &Binding<'a>,
    facts: &Facts<'_, '_>,
    aux: &ObjectProperty,
    aux_links: &mut BTreeSet<(usize, usize)>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let mut conds: Vec<(usize, C)> = Vec::new();
    for atom in body {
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
                                Some(true) => GroundAtom::False,
                                Some(false) => GroundAtom::Cond(ia, (*ce).clone()),
                                None => return Ok(false),
                            }
                        } else {
                            GroundAtom::Cond(ia, (*ce).clone())
                        }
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
                                if *u == i1 && builtins::owl_literal_eq(l, lit) == Some(false) {
                                    functional_false = true;
                                    break;
                                }
                            }
                        }
                        if functional_false {
                            GroundAtom::False
                        } else {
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
                    GroundAtom::Cond(i1, C::DataSomeValuesFrom(vec![dp.clone()], dr.clone()))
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
                        Some(false) => GroundAtom::Cond(i1, singleton(&facts.inds[i2])),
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
            FoldedBodyAtom::GroundBuiltIn(bi, lits) => {
                let refs: Vec<Option<&Literal>> = lits.iter().map(Some).collect();
                match builtins::eval(bi.as_str(), &refs) {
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
            GroundAtom::Cond(ind, ce) => conds.push((ind, ce)),
        }
    }

    let aux_ope = ObjectPropertyExpression::Property(aux.clone());
    let anchor = conds.first().map(|(i, _)| *i).unwrap_or(0);

    if head.is_empty() {
        if conds.is_empty() && facts.inds.is_empty() {
            let ax = K::SubClassOf(thing(), nothing());
            out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
            out_held.push(out, ax, s.limits)?;
            return Ok(true);
        }
        return emit_encoded_implication(
            anchor,
            nothing(),
            &conds,
            facts,
            &aux_ope,
            aux_links,
            out,
            out_held,
            s,
        );
    }

    for hatom in head {
        let (h_ind, h_ce, direct_ax) = match hatom {
            SwrlAtom::ClassAtom(ce, a) => {
                let Some(ia) = resolve_iarg(a, binding, facts) else {
                    return Ok(false);
                };
                match facts.has_class_expr(ia, ce, s)? {
                    Some(true) => continue,
                    Some(false) => {}
                    None => return Ok(false),
                }
                (
                    ia,
                    ce.clone(),
                    K::ClassAssertion(ce.clone(), Individual::Named(facts.inds[ia].clone())),
                )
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
                (
                    i1,
                    C::ObjectHasValue(p.clone(), Individual::Named(facts.inds[i2].clone())),
                    K::ObjectPropertyAssertion(
                        p.clone(),
                        Individual::Named(facts.inds[i1].clone()),
                        Individual::Named(facts.inds[i2].clone()),
                    ),
                )
            }
            SwrlAtom::DataPropertyAtom(dp, a1, SwrlDArg::Literal(lit)) => {
                let Some(i1) = resolve_iarg(a1, binding, facts) else {
                    return Ok(false);
                };
                match facts.has_data_edge(dp.as_str(), i1, lit, s)? {
                    Some(true) => continue,
                    Some(false) => {}
                    None => return Ok(false),
                }
                (
                    i1,
                    C::DataHasValue(dp.clone(), lit.clone()),
                    K::DataPropertyAssertion(
                        dp.clone(),
                        Individual::Named(facts.inds[i1].clone()),
                        lit.clone(),
                    ),
                )
            }
            SwrlAtom::SameIndividualAtom(a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    return Ok(false);
                };
                if facts.same(i1, i2) {
                    continue;
                }
                let mut set = BTreeSet::new();
                set.insert(Individual::Named(facts.inds[i1].clone()));
                set.insert(Individual::Named(facts.inds[i2].clone()));
                (i1, singleton(&facts.inds[i2]), K::SameIndividual(set))
            }
            SwrlAtom::DifferentIndividualsAtom(a1, a2) => {
                let (Some(i1), Some(i2)) = (
                    resolve_iarg(a1, binding, facts),
                    resolve_iarg(a2, binding, facts),
                ) else {
                    return Ok(false);
                };
                match facts.diff(i1, i2, s)? {
                    Some(true) => continue,
                    Some(false) => {}
                    None => return Ok(false),
                }
                let ms = Multiset::from(vec![
                    Individual::Named(facts.inds[i1].clone()),
                    Individual::Named(facts.inds[i2].clone()),
                ]);
                (
                    i1,
                    C::ObjectComplementOf(Box::new(singleton(&facts.inds[i2]))),
                    K::DifferentIndividuals(ms),
                )
            }
            SwrlAtom::DataRangeAtom(dr, SwrlDArg::Literal(lit)) => {
                match facts.eval_data_range(dr, lit, s)? {
                    Some(true) => continue,
                    Some(false) => {
                        if conds.is_empty() && facts.inds.is_empty() {
                            let ax = K::SubClassOf(thing(), nothing());
                            out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
                            out_held.push(out, ax, s.limits)?;
                            continue;
                        }
                        (
                            anchor,
                            nothing(),
                            K::ClassAssertion(
                                nothing(),
                                Individual::Named(facts.inds[anchor].clone()),
                            ),
                        )
                    }
                    None => return Ok(false),
                }
            }
            _ => return Ok(false),
        };
        if conds.is_empty() {
            if out.len() >= MAX_GROUND_CLAUSES {
                return Ok(false);
            }
            out_held.grow(dl_reduce::axiom_retained_heap_bytes(&direct_ax), s.limits)?;
            out_held.push(out, direct_ax, s.limits)?;
        } else if !emit_encoded_implication(
            h_ind, h_ce, &conds, facts, &aux_ope, aux_links, out, out_held, s,
        )? {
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
    aux_ope: &ObjectPropertyExpression,
    aux_links: &mut BTreeSet<(usize, usize)>,
    out: &mut Vec<K>,
    out_held: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    if out.len() >= MAX_GROUND_CLAUSES {
        return Ok(false);
    }
    let mut lhs_parts = Vec::with_capacity(conds.len() + 1);
    lhs_parts.push(singleton(&facts.inds[h_ind]));
    for (b_ind, b_ce) in conds {
        if *b_ind == h_ind {
            lhs_parts.push(b_ce.clone());
        } else {
            aux_links.insert((h_ind, *b_ind));
            let inner = intersect_ces(vec![singleton(&facts.inds[*b_ind]), b_ce.clone()]);
            lhs_parts.push(C::ObjectSomeValuesFrom(aux_ope.clone(), Box::new(inner)));
        }
    }
    let ax = K::SubClassOf(intersect_ces(lhs_parts), h_ce);
    out_held.grow(dl_reduce::axiom_retained_heap_bytes(&ax), s.limits)?;
    out_held.push(out, ax, s.limits)?;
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
    aux_links: &mut BTreeSet<(usize, usize)>,
    s: &Scratch<'m>,
) -> Result<Option<(Vec<K>, Held<'m>)>, Error> {
    // Verify every data variable in body/head comes from a FunctionalDataProperty or a
    // functional swrlb built-in whose inputs are all bound.
    let mut dp_sources: Vec<(&str, &DataProperty, &SwrlIArg)> = Vec::new();
    let mut ind_vars: BTreeSet<&str> = BTreeSet::new();
    let mut has_builtins = false;
    for atom in &rule.body {
        match atom {
            SwrlAtom::ClassAtom(_, SwrlIArg::Variable(v)) => {
                ind_vars.insert(v.as_str());
            }
            SwrlAtom::ObjectPropertyAtom(_, a, b)
            | SwrlAtom::SameIndividualAtom(a, b)
            | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                if let SwrlIArg::Variable(v) = a {
                    ind_vars.insert(v.as_str());
                }
                if let SwrlIArg::Variable(v) = b {
                    ind_vars.insert(v.as_str());
                }
            }
            SwrlAtom::DataPropertyAtom(dp, a, SwrlDArg::Variable(dv)) => {
                if !facts.functional_dp.contains(dp.as_str()) {
                    return Ok(None);
                }
                if let SwrlIArg::Variable(v) = a {
                    ind_vars.insert(v.as_str());
                }
                dp_sources.push((dv.as_str(), dp, a));
            }
            SwrlAtom::DataPropertyAtom(_, SwrlIArg::Variable(v), _) => {
                ind_vars.insert(v.as_str());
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
    let vars: Vec<&str> = ind_vars.into_iter().collect();
    let (mut doms, _domains_held) = all_domains(vars.len(), facts.inds.len(), s)?;
    for (i, &v) in vars.iter().enumerate() {
        for atom in &rule.body {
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
                let pos = vars.iter().position(|&x| x == v.as_str()).unwrap();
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
    let mut ind_bind: BTreeMap<&str, usize> = BTreeMap::new();
    let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
    while !stack.is_empty() {
        if !s.spend(1)? {
            return Ok(None);
        }
        let depth = stack.len() - 1;
        if depth == vars.len() {
            // Resolve all functional data values for this individual assignment.
            let mut data_bind: BTreeMap<&str, Literal> = BTreeMap::new();
            let mut body_false = false;
            for &(dv, dp, subj) in &dp_sources {
                let u = match subj {
                    SwrlIArg::Variable(v) => ind_bind[v.as_str()],
                    SwrlIArg::Individual(Individual::Named(ni)) => facts.ind_idx[ni.as_str()],
                    _ => return Ok(None),
                };
                let mut found_lit = None;
                for (x, l) in &facts.data_edges[dp.as_str()] {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if *x == u {
                        found_lit = Some(l.clone());
                        break;
                    }
                }
                let lit = found_lit.unwrap();
                if let Some(prev) = data_bind.get(dv) {
                    match builtins::owl_literal_eq(prev, &lit) {
                        Some(true) => {}
                        Some(false) => {
                            body_false = true;
                            break;
                        }
                        None => return Ok(None),
                    }
                } else {
                    data_bind.insert(dv, lit);
                }
            }
            if !body_false {
                // Evaluate built-ins in passes until all bind/evaluate.
                let mut pending_bi: Vec<usize> = rule
                    .body
                    .iter()
                    .enumerate()
                    .filter_map(|(i, a)| matches!(a, SwrlAtom::BuiltInAtom(..)).then_some(i))
                    .collect();
                let mut progress = true;
                while progress && !pending_bi.is_empty() && !body_false {
                    progress = false;
                    let mut next = Vec::new();
                    for bi_idx in pending_bi {
                        let SwrlAtom::BuiltInAtom(bi, args) = &rule.body[bi_idx] else {
                            unreachable!()
                        };
                        let lits: Vec<Option<Literal>> = args
                            .iter()
                            .map(|a| match a {
                                SwrlDArg::Variable(v) => data_bind.get(v.as_str()).cloned(),
                                SwrlDArg::Literal(l) => Some(l.clone()),
                            })
                            .collect();
                        let refs: Vec<Option<&Literal>> = lits.iter().map(Option::as_ref).collect();
                        match builtins::eval(bi.as_str(), &refs) {
                            builtins::EvalResult::True => progress = true,
                            builtins::EvalResult::False => {
                                body_false = true;
                                break;
                            }
                            builtins::EvalResult::BindFirst(val) => {
                                if let Some(SwrlDArg::Variable(v0)) = args.first() {
                                    data_bind.insert(v0.as_str(), val);
                                    progress = true;
                                } else {
                                    return Ok(None);
                                }
                            }
                            builtins::EvalResult::Defer => next.push(bi_idx),
                            builtins::EvalResult::Unknown => return Ok(None),
                        }
                    }
                    pending_bi = next;
                }
                if !body_false && !pending_bi.is_empty() {
                    return Ok(None);
                }
            }
            if !body_false {
                // Check DataRangeAtoms
                for atom in &rule.body {
                    if let SwrlAtom::DataRangeAtom(dr, darg) = atom {
                        let lit = match darg {
                            SwrlDArg::Variable(v) => match data_bind.get(v.as_str()) {
                                Some(l) => l,
                                None => return Ok(None),
                            },
                            SwrlDArg::Literal(l) => l,
                        };
                        match facts.eval_data_range(dr, lit, s)? {
                            Some(true) => {}
                            Some(false) => {
                                body_false = true;
                                break;
                            }
                            None => return Ok(None),
                        }
                    }
                }
            }
            if !body_false {
                // Build non-data folded body + grounded head and emit via emit_ground_clause!
                let binding = Binding {
                    ind: ind_bind.clone(),
                    data: data_bind.clone(),
                };
                let mut folded_body = Vec::new();
                for atom in &rule.body {
                    match atom {
                        SwrlAtom::ClassAtom(c, a) => folded_body.push(FoldedBodyAtom::Class(c, a)),
                        SwrlAtom::ObjectPropertyAtom(p, a, b) => {
                            folded_body.push(FoldedBodyAtom::ObjProp(p, a, b))
                        }
                        SwrlAtom::SameIndividualAtom(a, b) => {
                            folded_body.push(FoldedBodyAtom::Same(a, b))
                        }
                        SwrlAtom::DifferentIndividualsAtom(a, b) => {
                            folded_body.push(FoldedBodyAtom::Diff(a, b))
                        }
                        SwrlAtom::DataPropertyAtom(dp, a, SwrlDArg::Literal(l)) => {
                            folded_body.push(FoldedBodyAtom::DataVal(dp, a, l))
                        }
                        SwrlAtom::DataPropertyAtom(..)
                        | SwrlAtom::DataRangeAtom(..)
                        | SwrlAtom::BuiltInAtom(..) => {}
                    }
                }
                // Ground any data variables in rule.head
                let mut ground_head = Vec::with_capacity(rule.head.len());
                for hatom in &rule.head {
                    match hatom {
                        SwrlAtom::DataPropertyAtom(dp, a, SwrlDArg::Variable(v)) => {
                            let Some(lit) = data_bind.get(v.as_str()) else {
                                return Ok(None);
                            };
                            ground_head.push(SwrlAtom::DataPropertyAtom(
                                dp.clone(),
                                a.clone(),
                                SwrlDArg::Literal(lit.clone()),
                            ));
                        }
                        SwrlAtom::DataRangeAtom(dr, SwrlDArg::Variable(v)) => {
                            let Some(lit) = data_bind.get(v.as_str()) else {
                                return Ok(None);
                            };
                            ground_head.push(SwrlAtom::DataRangeAtom(
                                dr.clone(),
                                SwrlDArg::Literal(lit.clone()),
                            ));
                        }
                        other => ground_head.push(other.clone()),
                    }
                }
                if !emit_ground_clause(
                    &folded_body,
                    &ground_head,
                    &binding,
                    facts,
                    aux,
                    aux_links,
                    &mut out,
                    &mut out_held,
                    s,
                )? {
                    return Ok(None);
                }
            }
            stack.pop();
            continue;
        }
        let pos = stack[depth].1;
        if pos >= doms[depth].len() {
            ind_bind.remove(vars[depth]);
            stack.pop();
        } else {
            ind_bind.insert(vars[depth], doms[depth][pos]);
            stack[depth].1 = pos + 1;
            stack.push((depth + 1, 0));
        }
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
        visit_axiom_entities(ax, &mut |e| {
            match e {
                EntityRef::Class(c) => {
                    if is_rule {
                        s.push(&mut rule_mentioned_classes, c.clone())?;
                    }
                    s.push(&mut classes, c.clone())?;
                }
                EntityRef::NamedIndividual(n) => {
                    if is_rule {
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
                if rule_is_supported(r) {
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
    if unsupported_rules.is_empty()
        && individuals.is_empty()
        && supported_rules.iter().all(|r| rule_has_ind_var(r))
    {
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
