//! Algebraic cardinality reasoning for OWL 2 DL qualified number restrictions (F24, item 603).
//!
//! Encodes qualified cardinality restrictions (`≥n R.C`, `≤m R.D`, `=k R.E`, `∀R.G`) over a
//! connected role component into a compact system of linear inequalities over non-negative
//! integer counts of disjoint Venn regions `(role_set, concept_assignment)`.
//!
//! Feasibility and forced bounds are decided by an exact two-phase rational Simplex solver
//! (with Bland's anti-cycling rule) combined with branch-and-bound over fractional integer
//! variables, so runtime and memory depend on the number of concepts and roles rather than
//! the magnitude of the cardinality bounds `n` and `m`.

use super::index::{Ex, Role};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Ordering;
use std::ops::{Add, Div, Mul, Neg, Sub};

// ============================================================================
// Exact Arbitrary-Precision Integer & Rational Arithmetic (i128 fast path)
// ============================================================================

/// Exact signed arbitrary-precision integer with a zero-allocation `i128` fast path.
#[derive(Clone, Debug)]
enum ExactInt {
    Small(i128),
    /// Sign-magnitude little-endian base-2^64 integer. Invariant: `limbs` has no
    /// trailing zeros, `limbs` is non-empty, and the value does not fit in `i128`.
    Big {
        neg: bool,
        limbs: Vec<u64>,
    },
}

impl ExactInt {
    const ZERO: Self = Self::Small(0);
    const ONE: Self = Self::Small(1);

    #[inline]
    fn from_u128(v: u128) -> Self {
        if let Ok(s) = i128::try_from(v) {
            Self::Small(s)
        } else {
            let lo = v as u64;
            let hi = (v >> 64) as u64;
            Self::from_mag(false, vec![lo, hi])
        }
    }

    fn from_mag(neg: bool, mut limbs: Vec<u64>) -> Self {
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        if limbs.is_empty() {
            return Self::Small(0);
        }
        if limbs.len() <= 2 {
            let lo = u128::from(limbs[0]);
            let hi = if limbs.len() == 2 {
                u128::from(limbs[1])
            } else {
                0
            };
            let mag = lo | (hi << 64);
            if !neg {
                if let Ok(v) = i128::try_from(mag) {
                    return Self::Small(v);
                }
            } else if mag == (1u128 << 127) {
                return Self::Small(i128::MIN);
            } else if mag < (1u128 << 127) {
                return Self::Small(-(mag as i128));
            }
        }
        Self::Big { neg, limbs }
    }

    #[inline]
    fn is_zero(&self) -> bool {
        matches!(self, Self::Small(0))
    }

    #[inline]
    fn is_neg(&self) -> bool {
        match self {
            Self::Small(v) => *v < 0,
            Self::Big { neg, .. } => *neg,
        }
    }

    #[inline]
    fn is_pos(&self) -> bool {
        match self {
            Self::Small(v) => *v > 0,
            Self::Big { neg, .. } => !*neg,
        }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Small(_) => 0,
            Self::Big { limbs, .. } => limbs.capacity().saturating_mul(size_of::<u64>()),
        }
    }

    fn negate(&self) -> Self {
        match self {
            Self::Small(v) => match v.checked_neg() {
                Some(n) => Self::Small(n),
                None => Self::Big {
                    neg: false,
                    limbs: vec![0, 1u64 << 63],
                },
            },
            Self::Big { neg, limbs } => Self::from_mag(!neg, limbs.clone()),
        }
    }

    fn to_mag(&self) -> (bool, Vec<u64>) {
        match self {
            Self::Small(0) => (false, Vec::new()),
            Self::Small(v) => {
                let neg = *v < 0;
                let mag = v.unsigned_abs();
                let lo = mag as u64;
                let hi = (mag >> 64) as u64;
                if hi == 0 {
                    (neg, vec![lo])
                } else {
                    (neg, vec![lo, hi])
                }
            }
            Self::Big { neg, limbs } => (*neg, limbs.clone()),
        }
    }

    fn to_u128(&self) -> Option<u128> {
        match self {
            Self::Small(v) => u128::try_from(*v).ok(),
            Self::Big { neg, limbs } => {
                if *neg || limbs.len() > 2 {
                    return None;
                }
                let lo = u128::from(*limbs.first().unwrap_or(&0));
                let hi = u128::from(*limbs.get(1).unwrap_or(&0));
                Some(lo | (hi << 64))
            }
        }
    }

    fn cmp_mag(a: &[u64], b: &[u64]) -> Ordering {
        match a.len().cmp(&b.len()) {
            Ordering::Equal => {
                for i in (0..a.len()).rev() {
                    match a[i].cmp(&b[i]) {
                        Ordering::Equal => {}
                        ord => return ord,
                    }
                }
                Ordering::Equal
            }
            ord => ord,
        }
    }

    fn add_mag(a: &[u64], b: &[u64]) -> Vec<u64> {
        let len = a.len().max(b.len());
        let mut out = Vec::with_capacity(len + 1);
        let mut carry = 0u128;
        for i in 0..len {
            let av = u128::from(*a.get(i).unwrap_or(&0));
            let bv = u128::from(*b.get(i).unwrap_or(&0));
            let sum = av + bv + carry;
            out.push(sum as u64);
            carry = sum >> 64;
        }
        if carry != 0 {
            out.push(carry as u64);
        }
        out
    }

    /// Requires `a >= b`.
    fn sub_mag(a: &[u64], b: &[u64]) -> Vec<u64> {
        let mut out = Vec::with_capacity(a.len());
        let mut borrow = 0i128;
        for (i, &aw) in a.iter().enumerate() {
            let av = i128::from(aw);
            let bv = i128::from(*b.get(i).unwrap_or(&0));
            let diff = av - bv - borrow;
            if diff < 0 {
                out.push((diff + (1i128 << 64)) as u64);
                borrow = 1;
            } else {
                out.push(diff as u64);
                borrow = 0;
            }
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        out
    }

    fn mul_mag(a: &[u64], b: &[u64]) -> Vec<u64> {
        if a.is_empty() || b.is_empty() {
            return Vec::new();
        }
        let mut out = vec![0u64; a.len() + b.len()];
        for (i, &av) in a.iter().enumerate() {
            let mut carry = 0u128;
            for (j, &bv) in b.iter().enumerate() {
                let prod = u128::from(av) * u128::from(bv) + u128::from(out[i + j]) + carry;
                out[i + j] = prod as u64;
                carry = prod >> 64;
            }
            out[i + b.len()] = carry as u64;
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        out
    }

    fn bit_len(a: &[u64]) -> usize {
        if a.is_empty() {
            return 0;
        }
        let top = *a.last().unwrap();
        (a.len() - 1) * 64 + (64 - top.leading_zeros() as usize)
    }

    fn get_bit(a: &[u64], bit: usize) -> bool {
        let word = bit / 64;
        let off = bit % 64;
        a.get(word).is_some_and(|w| (w >> off) & 1 != 0)
    }

    fn set_bit(a: &mut Vec<u64>, bit: usize) {
        let word = bit / 64;
        let off = bit % 64;
        if a.len() <= word {
            a.resize(word + 1, 0);
        }
        a[word] |= 1u64 << off;
    }

    fn shl1(a: &mut Vec<u64>) {
        let mut carry = 0u64;
        for w in a.iter_mut() {
            let next = *w >> 63;
            *w = (*w << 1) | carry;
            carry = next;
        }
        if carry != 0 {
            a.push(carry);
        }
    }

    /// Exact unsigned division returning `(quotient, remainder)`. Requires `b` non-empty.
    fn div_rem_mag(a: &[u64], b: &[u64]) -> (Vec<u64>, Vec<u64>) {
        debug_assert!(!b.is_empty());
        match Self::cmp_mag(a, b) {
            Ordering::Less => return (Vec::new(), a.to_vec()),
            Ordering::Equal => return (vec![1], Vec::new()),
            Ordering::Greater => {}
        }
        if b.len() == 1 {
            let d = u128::from(b[0]);
            let mut q = vec![0u64; a.len()];
            let mut rem = 0u128;
            for i in (0..a.len()).rev() {
                let cur = (rem << 64) | u128::from(a[i]);
                q[i] = (cur / d) as u64;
                rem = cur % d;
            }
            while q.last() == Some(&0) {
                q.pop();
            }
            let r = if rem == 0 {
                Vec::new()
            } else {
                vec![rem as u64]
            };
            return (q, r);
        }
        // Binary long division on normalized limbs.
        let bits = Self::bit_len(a);
        let mut q = Vec::new();
        let mut r = Vec::new();
        for bit in (0..bits).rev() {
            Self::shl1(&mut r);
            if Self::get_bit(a, bit) {
                if r.is_empty() {
                    r.push(1);
                } else {
                    r[0] |= 1;
                }
            }
            if Self::cmp_mag(&r, b) != Ordering::Less {
                r = Self::sub_mag(&r, b);
                Self::set_bit(&mut q, bit);
            }
        }
        while q.last() == Some(&0) {
            q.pop();
        }
        while r.last() == Some(&0) {
            r.pop();
        }
        (q, r)
    }

    fn gcd_mag(mut a: Vec<u64>, mut b: Vec<u64>) -> Vec<u64> {
        while !b.is_empty() {
            if a.len() <= 2 && b.len() <= 2 {
                let mut av = u128::from(*a.first().unwrap_or(&0))
                    | (u128::from(*a.get(1).unwrap_or(&0)) << 64);
                let mut bv = u128::from(*b.first().unwrap_or(&0))
                    | (u128::from(*b.get(1).unwrap_or(&0)) << 64);
                while bv != 0 {
                    let t = av % bv;
                    av = bv;
                    bv = t;
                }
                if av == 0 {
                    return Vec::new();
                }
                let lo = av as u64;
                let hi = (av >> 64) as u64;
                return if hi == 0 { vec![lo] } else { vec![lo, hi] };
            }
            let (_, r) = Self::div_rem_mag(&a, &b);
            a = b;
            b = r;
        }
        a
    }

    fn div_rem_pos(&self, den: &Self) -> (Self, Self) {
        debug_assert!(den.is_pos());
        if let (Self::Small(a), Self::Small(b)) = (self, den)
            && *a != i128::MIN
        {
            return (Self::Small(*a / *b), Self::Small(*a % *b));
        }
        let (aneg, am) = self.to_mag();
        let (_, bm) = den.to_mag();
        let (qm, rm) = Self::div_rem_mag(&am, &bm);
        (Self::from_mag(aneg, qm), Self::from_mag(aneg, rm))
    }

    fn gcd(a: &Self, b: &Self) -> Self {
        if let (Self::Small(x), Self::Small(y)) = (a, b) {
            let mut av = x.unsigned_abs();
            let mut bv = y.unsigned_abs();
            while bv != 0 {
                let t = av % bv;
                av = bv;
                bv = t;
            }
            return Self::from_u128(av);
        }
        let (_, am) = a.to_mag();
        let (_, bm) = b.to_mag();
        Self::from_mag(false, Self::gcd_mag(am, bm))
    }
}

impl PartialEq for ExactInt {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for ExactInt {}

impl PartialOrd for ExactInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ExactInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Small(a), Self::Small(b)) => a.cmp(b),
            _ => {
                let (aneg, am) = self.to_mag();
                let (bneg, bm) = other.to_mag();
                match (aneg, bneg) {
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => Self::cmp_mag(&am, &bm),
                    (true, true) => Self::cmp_mag(&bm, &am),
                }
            }
        }
    }
}

impl Add for &ExactInt {
    type Output = ExactInt;
    fn add(self, rhs: &ExactInt) -> ExactInt {
        if let (ExactInt::Small(a), ExactInt::Small(b)) = (self, rhs)
            && let Some(sum) = a.checked_add(*b)
        {
            return ExactInt::Small(sum);
        }
        let (aneg, am) = self.to_mag();
        let (bneg, bm) = rhs.to_mag();
        if aneg == bneg {
            ExactInt::from_mag(aneg, ExactInt::add_mag(&am, &bm))
        } else {
            match ExactInt::cmp_mag(&am, &bm) {
                Ordering::Equal => ExactInt::ZERO,
                Ordering::Greater => ExactInt::from_mag(aneg, ExactInt::sub_mag(&am, &bm)),
                Ordering::Less => ExactInt::from_mag(bneg, ExactInt::sub_mag(&bm, &am)),
            }
        }
    }
}

impl Sub for &ExactInt {
    type Output = ExactInt;
    fn sub(self, rhs: &ExactInt) -> ExactInt {
        if let (ExactInt::Small(a), ExactInt::Small(b)) = (self, rhs)
            && let Some(diff) = a.checked_sub(*b)
        {
            return ExactInt::Small(diff);
        }
        self + &rhs.negate()
    }
}

impl Mul for &ExactInt {
    type Output = ExactInt;
    fn mul(self, rhs: &ExactInt) -> ExactInt {
        if let (ExactInt::Small(a), ExactInt::Small(b)) = (self, rhs)
            && let Some(prod) = a.checked_mul(*b)
        {
            return ExactInt::Small(prod);
        }
        let (aneg, am) = self.to_mag();
        let (bneg, bm) = rhs.to_mag();
        if am.is_empty() || bm.is_empty() {
            return ExactInt::ZERO;
        }
        ExactInt::from_mag(aneg ^ bneg, ExactInt::mul_mag(&am, &bm))
    }
}

/// Exact rational number `num / den` in lowest terms with `den > 0`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rat {
    num: ExactInt,
    den: ExactInt,
}

impl Rat {
    pub(crate) const ZERO: Self = Self {
        num: ExactInt::ZERO,
        den: ExactInt::ONE,
    };
    pub(crate) const ONE: Self = Self {
        num: ExactInt::ONE,
        den: ExactInt::ONE,
    };

    #[inline]
    pub(crate) fn from_i128(v: i128) -> Self {
        Self {
            num: ExactInt::Small(v),
            den: ExactInt::ONE,
        }
    }

    #[inline]
    pub(crate) fn from_u128(v: u128) -> Self {
        Self {
            num: ExactInt::from_u128(v),
            den: ExactInt::ONE,
        }
    }

    fn new(mut num: ExactInt, mut den: ExactInt) -> Self {
        debug_assert!(!den.is_zero(), "division by zero in Rat");
        if num.is_zero() {
            return Self::ZERO;
        }
        if den.is_neg() {
            num = num.negate();
            den = den.negate();
        }
        if den == ExactInt::ONE {
            return Self { num, den };
        }
        let g = ExactInt::gcd(&num, &den);
        if g == ExactInt::ONE {
            Self { num, den }
        } else {
            let (n, _) = num.div_rem_pos(&g);
            let (d, _) = den.div_rem_pos(&g);
            Self { num: n, den: d }
        }
    }

    #[inline]
    pub(crate) fn is_zero(&self) -> bool {
        self.num.is_zero()
    }

    #[inline]
    pub(crate) fn is_neg(&self) -> bool {
        self.num.is_neg()
    }

    #[inline]
    pub(crate) fn is_pos(&self) -> bool {
        self.num.is_pos()
    }

    #[inline]
    pub(crate) fn is_int(&self) -> bool {
        self.den == ExactInt::ONE
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.num.heap_bytes().saturating_add(self.den.heap_bytes())
    }

    #[inline]
    fn exact_limbs(x: &ExactInt) -> usize {
        match x {
            ExactInt::Small(_) => 2,
            ExactInt::Big { limbs, .. } => limbs.len().max(2),
        }
    }

    /// Conservative upper bound on transient heap bytes simultaneously live during a binary
    /// rational operation (`+`, `-`, `*`, `/`, `cmp`, `frac_distance`, `floor`/`ceil`).
    fn binop_scratch(&self, other: &Self) -> usize {
        let na = Self::exact_limbs(&self.num);
        let da = Self::exact_limbs(&self.den);
        let nb = Self::exact_limbs(&other.num);
        let db = Self::exact_limbs(&other.den);
        let l = (na.saturating_add(db))
            .max(nb.saturating_add(da))
            .max(na.saturating_add(nb))
            .max(da.saturating_add(db))
            .saturating_add(2);
        l.saturating_mul(12).saturating_mul(size_of::<u64>())
    }

    /// Conservative upper bound on transient heap bytes simultaneously live during
    /// `self - (factor * prow)`.
    fn mul_sub_scratch(&self, factor: &Self, prow: &Self) -> usize {
        let mul_limbs = Self::exact_limbs(&factor.num)
            .saturating_add(Self::exact_limbs(&prow.num))
            .max(Self::exact_limbs(&factor.den).saturating_add(Self::exact_limbs(&prow.den)))
            .saturating_add(2);
        let mul_result_bytes = mul_limbs.saturating_mul(2).saturating_mul(size_of::<u64>());
        let s1 = factor.binop_scratch(prow);
        let lc = Self::exact_limbs(&self.num)
            .max(Self::exact_limbs(&self.den))
            .saturating_add(mul_limbs)
            .saturating_add(2);
        let s2 = lc.saturating_mul(12).saturating_mul(size_of::<u64>());
        mul_result_bytes.saturating_add(s1.max(s2))
    }

    /// Exact floor as `ExactInt` (for non-negative values, fits in `u128` when bounded).
    fn floor_int(&self) -> ExactInt {
        if self.is_int() {
            return self.num.clone();
        }
        let (q, r) = self.num.div_rem_pos(&self.den);
        if r.is_neg() { &q - &ExactInt::ONE } else { q }
    }

    /// Exact ceil as `ExactInt`.
    fn ceil_int(&self) -> ExactInt {
        if self.is_int() {
            return self.num.clone();
        }
        let (q, r) = self.num.div_rem_pos(&self.den);
        if r.is_pos() { &q + &ExactInt::ONE } else { q }
    }

    pub(crate) fn floor_u128(&self) -> Option<u128> {
        self.floor_int().to_u128()
    }

    pub(crate) fn ceil_u128(&self) -> Option<u128> {
        self.ceil_int().to_u128()
    }

    /// Distance from the nearest integer in `[0, 1/2]` (higher means more fractional).
    fn frac_distance(&self) -> Rat {
        if self.is_int() {
            return Rat::ZERO;
        }
        let f = self.floor_int();
        let frac = self
            - &Rat {
                num: f,
                den: ExactInt::ONE,
            };
        let one_minus = &Rat::ONE - &frac;
        if frac <= one_minus { frac } else { one_minus }
    }
}

impl PartialOrd for Rat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rat {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.den == other.den {
            return self.num.cmp(&other.num);
        }
        let lhs = &self.num * &other.den;
        let rhs = &other.num * &self.den;
        lhs.cmp(&rhs)
    }
}

impl Neg for &Rat {
    type Output = Rat;
    fn neg(self) -> Rat {
        Rat {
            num: self.num.negate(),
            den: self.den.clone(),
        }
    }
}

impl Add for &Rat {
    type Output = Rat;
    fn add(self, rhs: &Rat) -> Rat {
        if self.is_zero() {
            return rhs.clone();
        }
        if rhs.is_zero() {
            return self.clone();
        }
        if self.den == rhs.den {
            return Rat::new(&self.num + &rhs.num, self.den.clone());
        }
        let num = &(&self.num * &rhs.den) + &(&rhs.num * &self.den);
        let den = &self.den * &rhs.den;
        Rat::new(num, den)
    }
}

impl Sub for &Rat {
    type Output = Rat;
    fn sub(self, rhs: &Rat) -> Rat {
        if rhs.is_zero() {
            return self.clone();
        }
        if self.is_zero() {
            return -rhs;
        }
        if self.den == rhs.den {
            return Rat::new(&self.num - &rhs.num, self.den.clone());
        }
        let num = &(&self.num * &rhs.den) - &(&rhs.num * &self.den);
        let den = &self.den * &rhs.den;
        Rat::new(num, den)
    }
}

impl Mul for &Rat {
    type Output = Rat;
    fn mul(self, rhs: &Rat) -> Rat {
        if self.is_zero() || rhs.is_zero() {
            return Rat::ZERO;
        }
        Rat::new(&self.num * &rhs.num, &self.den * &rhs.den)
    }
}

impl Div for &Rat {
    type Output = Rat;
    fn div(self, rhs: &Rat) -> Rat {
        debug_assert!(!rhs.is_zero(), "division by zero in Rat");
        if self.is_zero() {
            return Rat::ZERO;
        }
        Rat::new(&self.num * &rhs.den, &self.den * &rhs.num)
    }
}

// ============================================================================
// Exact Two-Phase Rational Simplex + Branch-and-Bound ILP Solver
// ============================================================================

/// Sense of a linear inequality over non-negative variables `x_0..x_{n-1} >= 0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sense {
    /// `sum(a_j * x_j) <= rhs`
    Le,
    /// `sum(a_j * x_j) >= rhs`
    Ge,
    /// `sum(a_j * x_j) == rhs`
    Eq,
}

/// One sparse linear constraint over non-negative integer variables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinConstraint {
    /// Sorted unique `(var_index, coeff)` pairs with `coeff != 0`.
    pub(crate) terms: Vec<(usize, i64)>,
    pub(crate) sense: Sense,
    pub(crate) rhs: u128,
}

impl LinConstraint {
    /// Unit-coefficient sum `sum_{v in vars} x_v {<=, >=, ==} rhs`.
    pub(crate) fn unit_sum(vars: &[usize], sense: Sense, rhs: u128) -> Self {
        let mut terms: Vec<(usize, i64)> = vars.iter().map(|&v| (v, 1)).collect();
        terms.sort_unstable_by_key(|&(v, _)| v);
        terms.dedup_by(|b, a| {
            if a.0 == b.0 {
                a.1 += b.1;
                true
            } else {
                false
            }
        });
        terms.retain(|&(_, c)| c != 0);
        Self { terms, sense, rhs }
    }
}

pub(crate) fn lin_cons_bytes(cons: &[LinConstraint]) -> usize {
    let outer = cons.len().saturating_mul(size_of::<LinConstraint>());
    let inner: usize = cons
        .iter()
        .map(|c| c.terms.len().saturating_mul(size_of::<(usize, i64)>()))
        .sum();
    outer.saturating_add(inner)
}

/// Conservative heap size estimate for a hashbrown `FxHashMap` / `FxHashSet` table.
pub(crate) fn hash_table_bytes(cap: usize, entry_size: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let buckets = ((cap.saturating_mul(8)) / 7)
        .saturating_add(1)
        .next_power_of_two()
        .max(4);
    buckets
        .saturating_mul(entry_size.saturating_add(1))
        .saturating_add(16)
}

/// Cooperative cancellation, work metering, and scoped transient memory admission
/// for the exact Simplex/ILP and QCR solvers.
pub(crate) trait SolveHooks {
    /// Admits `bytes` of transient heap memory before allocation. Returns `false` if refused.
    fn grow(&mut self, bytes: usize) -> bool;
    /// Releases `bytes` of previously admitted transient heap memory after deallocation.
    fn release(&mut self, bytes: usize);
    /// Bills `units` of solver work and returns `true` if the solve must stop.
    fn poll_work(&mut self, units: usize) -> bool;
}

#[cfg(test)]
struct StopHooks<'a>(&'a dyn Fn() -> bool);

#[cfg(test)]
impl SolveHooks for StopHooks<'_> {
    fn grow(&mut self, _bytes: usize) -> bool {
        true
    }
    fn release(&mut self, _bytes: usize) {}
    fn poll_work(&mut self, _units: usize) -> bool {
        (self.0)()
    }
}

/// RAII tracker over [`SolveHooks`] guaranteeing all admitted scratch bytes are released
/// on normal return, exhaustion, cancellation, or unwind.
struct HookTracker<'a> {
    hooks: &'a mut dyn SolveHooks,
    held: usize,
    refused: bool,
    stopped: bool,
}

impl<'a> HookTracker<'a> {
    fn new(hooks: &'a mut dyn SolveHooks) -> Self {
        Self {
            hooks,
            held: 0,
            refused: false,
            stopped: false,
        }
    }

    #[inline]
    fn held(&self) -> usize {
        self.held
    }

    #[inline]
    fn take(&mut self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        let Some(next) = self.held.checked_add(bytes) else {
            self.refused = true;
            self.stopped = true;
            return false;
        };
        if self.hooks.grow(bytes) {
            self.held = next;
            true
        } else {
            self.refused = true;
            self.stopped = true;
            false
        }
    }

    #[inline]
    fn release(&mut self, bytes: usize) {
        let d = bytes.min(self.held);
        if d > 0 {
            self.held -= d;
            self.hooks.release(d);
        }
    }

    #[inline]
    fn release_to(&mut self, mark: usize) {
        if self.held > mark {
            let d = self.held - mark;
            self.held = mark;
            self.hooks.release(d);
        }
    }

    #[inline]
    fn poll(&mut self, units: usize) -> bool {
        if self.stopped {
            return true;
        }
        if self.hooks.poll_work(units) {
            self.stopped = true;
            true
        } else {
            false
        }
    }
}

impl Drop for HookTracker<'_> {
    fn drop(&mut self) {
        if self.held > 0 {
            let d = self.held;
            self.held = 0;
            self.hooks.release(d);
        }
    }
}

/// Budgets for the algebraic LP / ILP solver.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SolveBudget {
    /// Maximum simplex pivots per LP solve.
    pub(crate) max_pivots: usize,
    /// Maximum branch-and-bound nodes per ILP check.
    pub(crate) max_bb_nodes: usize,
    /// Maximum Venn regions allowed for one QCR component.
    pub(crate) max_regions: usize,
    /// Maximum distinct roles in one connected component.
    pub(crate) max_roles: usize,
    /// Maximum distinct concept atoms in one connected component.
    pub(crate) max_atoms: usize,
}

impl Default for SolveBudget {
    fn default() -> Self {
        Self {
            max_pivots: 4096,
            max_bb_nodes: 256,
            max_regions: 256,
            max_roles: 12,
            max_atoms: 14,
        }
    }
}

/// Outcome of an LP feasibility or optimization call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LpStatus {
    /// Optimal finite objective value.
    Optimal(Rat),
    /// Objective is unbounded below (`-inf`) for minimization.
    Unbounded,
    /// System has no non-negative real solution.
    Infeasible,
    /// Pivot budget exhausted.
    Budget,
    /// Cooperative stop signal fired.
    Stopped,
}

/// Outcome of an ILP feasibility check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IlpStatus {
    /// Satisfiable with an exact non-negative integer assignment.
    Sat(Vec<u128>),
    /// Proven unsatisfiable over non-negative integers.
    Unsat,
    /// Budget exhausted (simplex pivots or branch-and-bound nodes).
    Budget,
    /// Cooperative stop signal fired.
    Stopped,
}

/// Reusable two-phase rational simplex tableau after Phase I feasibility.
struct SimplexTableau {
    nvars: usize,
    /// Number of non-artificial columns (structural + slack/surplus).
    real_cols: usize,
    /// Active rows (constraints). Each row has length `cols + 1`, last entry is RHS.
    rows: Vec<Vec<Rat>>,
    /// Basic variable column for each row.
    basis: Vec<usize>,
}

impl SimplexTableau {
    fn heap_bytes(&self) -> usize {
        let mut total = self
            .rows
            .capacity()
            .saturating_mul(size_of::<Vec<Rat>>())
            .saturating_add(self.basis.capacity().saturating_mul(size_of::<usize>()));
        for row in &self.rows {
            total = total.saturating_add(row.capacity().saturating_mul(size_of::<Rat>()));
            for cell in row {
                total = total.saturating_add(cell.heap_bytes());
            }
        }
        total
    }

    /// Builds and solves Phase I to obtain a basic feasible solution for `constraints`.
    /// All transient buffers (and retained tableau storage, which stays charged on `hooks`
    /// while the returned `SimplexTableau` is live) are admitted through `hooks`.
    fn phase_one(
        nvars: usize,
        constraints: &[LinConstraint],
        max_pivots: usize,
        hooks: &mut HookTracker<'_>,
    ) -> Result<Self, LpStatus> {
        if hooks.poll(1) {
            return Err(LpStatus::Stopped);
        }
        let entry_mark = hooks.held();
        let active_bytes = constraints
            .len()
            .saturating_mul(size_of::<&LinConstraint>());
        if !hooks.take(active_bytes) {
            return Err(LpStatus::Stopped);
        }
        // Filter out trivially satisfied empty constraints and catch trivial clashes.
        let mut active: Vec<&LinConstraint> = Vec::with_capacity(constraints.len());
        for (ci, c) in constraints.iter().enumerate() {
            if ci.is_multiple_of(64) && hooks.poll(1) {
                drop(active);
                hooks.release_to(entry_mark);
                return Err(LpStatus::Stopped);
            }
            if c.terms.is_empty() {
                let holds = match c.sense {
                    Sense::Le => true, // 0 <= rhs (rhs is u128 >= 0)
                    Sense::Ge | Sense::Eq => c.rhs == 0,
                };
                if !holds {
                    drop(active);
                    hooks.release_to(entry_mark);
                    return Err(LpStatus::Infeasible);
                }
                continue;
            }
            if c.sense == Sense::Ge && c.rhs == 0 && c.terms.iter().all(|&(_, k)| k >= 0) {
                continue;
            }
            active.push(c);
        }
        let m = active.len();
        if m == 0 {
            drop(active);
            hooks.release_to(entry_mark);
            return Ok(Self {
                nvars,
                real_cols: nvars,
                rows: Vec::new(),
                basis: Vec::new(),
            });
        }

        // Count slack/surplus and artificial columns.
        let mut slack_cols = 0usize;
        let mut art_cols = 0usize;
        for c in &active {
            match c.sense {
                Sense::Le => slack_cols += 1,
                Sense::Ge => {
                    slack_cols += 1;
                    art_cols += 1;
                }
                Sense::Eq => {
                    art_cols += 1;
                }
            }
        }
        let real_cols = nvars.saturating_add(slack_cols);
        let total_cols = real_cols.saturating_add(art_cols);
        let width = total_cols.saturating_add(1);

        let rows_outer = m.checked_mul(size_of::<Vec<Rat>>());
        let rows_inner = m
            .checked_mul(width)
            .and_then(|n| n.checked_mul(size_of::<Rat>()));
        let basis_bytes = m.checked_mul(size_of::<usize>());
        let Some(tab_bytes) = rows_outer
            .and_then(|a| a.checked_add(rows_inner?))
            .and_then(|a| a.checked_add(basis_bytes?))
        else {
            drop(active);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Stopped);
        };
        if !hooks.take(tab_bytes) {
            drop(active);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Stopped);
        }

        let mut rows = vec![vec![Rat::ZERO; width]; m];
        let mut basis = vec![0usize; m];
        let mut next_slack = nvars;
        let mut next_art = real_cols;
        let mut limb_bytes = 0usize;

        for (i, c) in active.iter().enumerate() {
            if hooks.poll(c.terms.len().max(1)) {
                drop(rows);
                drop(basis);
                drop(active);
                hooks.release_to(entry_mark);
                return Err(LpStatus::Stopped);
            }
            for &(v, coeff) in &c.terms {
                debug_assert!(v < nvars);
                rows[i][v] = Rat::from_i128(i128::from(coeff));
            }
            let rhs_pre = if c.rhs > i128::MAX as u128 { 64 } else { 0 };
            if rhs_pre > 0 && !hooks.take(rhs_pre) {
                drop(rows);
                drop(basis);
                drop(active);
                hooks.release_to(entry_mark);
                return Err(LpStatus::Stopped);
            }
            let rhs_rat = Rat::from_u128(c.rhs);
            let rhs_heap = rhs_rat.heap_bytes();
            if rhs_heap > rhs_pre {
                if !hooks.take(rhs_heap - rhs_pre) {
                    drop(rhs_rat);
                    drop(rows);
                    drop(basis);
                    drop(active);
                    hooks.release_to(entry_mark);
                    return Err(LpStatus::Stopped);
                }
            } else if rhs_pre > rhs_heap {
                hooks.release(rhs_pre - rhs_heap);
            }
            limb_bytes = limb_bytes.saturating_add(rhs_heap);
            rows[i][total_cols] = rhs_rat;
            match c.sense {
                Sense::Le => {
                    let s = next_slack;
                    next_slack += 1;
                    rows[i][s] = Rat::ONE;
                    basis[i] = s;
                }
                Sense::Ge => {
                    let s = next_slack;
                    next_slack += 1;
                    let a = next_art;
                    next_art += 1;
                    rows[i][s] = Rat::from_i128(-1);
                    rows[i][a] = Rat::ONE;
                    basis[i] = a;
                }
                Sense::Eq => {
                    let a = next_art;
                    next_art += 1;
                    rows[i][a] = Rat::ONE;
                    basis[i] = a;
                }
            }
        }
        drop(active);
        hooks.release(active_bytes);

        // If no artificial variables were needed, the origin (all structural = 0) is already BFS!
        if art_cols == 0 {
            return Ok(Self {
                nvars,
                real_cols,
                rows,
                basis,
            });
        }

        // Phase I objective: minimize sum of artificial variables.
        // Row representation: sum_c obj[c] * v_c - w = obj[total_cols]  =>  w = -obj[total_cols].
        let Some(obj_bytes) = width.checked_mul(size_of::<Rat>()) else {
            drop(rows);
            drop(basis);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Stopped);
        };
        if !hooks.take(obj_bytes) {
            drop(rows);
            drop(basis);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Stopped);
        }
        let mut obj = vec![Rat::ZERO; width];
        for slot in &mut obj[real_cols..total_cols] {
            *slot = Rat::ONE;
        }
        // Eliminate basic artificial variables from the Phase I objective row.
        for (i, &b) in basis.iter().enumerate() {
            if b >= real_cols {
                if hooks.poll(width) {
                    drop(obj);
                    drop(rows);
                    drop(basis);
                    hooks.release_to(entry_mark);
                    return Err(LpStatus::Stopped);
                }
                for (oc, rc) in obj.iter_mut().zip(rows[i].iter()) {
                    if !rc.is_zero() {
                        let op_scratch = oc.binop_scratch(rc);
                        if !hooks.take(op_scratch) {
                            drop(obj);
                            drop(rows);
                            drop(basis);
                            hooks.release_to(entry_mark);
                            return Err(LpStatus::Stopped);
                        }
                        let old_h = oc.heap_bytes();
                        let next_val = &*oc - rc;
                        let new_h = next_val.heap_bytes();
                        *oc = next_val;
                        hooks.release(op_scratch);
                        if new_h > old_h {
                            let delta = new_h - old_h;
                            if !hooks.take(delta) {
                                drop(obj);
                                drop(rows);
                                drop(basis);
                                hooks.release_to(entry_mark);
                                return Err(LpStatus::Stopped);
                            }
                            limb_bytes = limb_bytes.saturating_add(delta);
                        } else if old_h > new_h {
                            let back = old_h - new_h;
                            limb_bytes = limb_bytes.saturating_sub(back);
                            hooks.release(back);
                        }
                    }
                }
            }
        }

        // Run Bland's simplex on Phase I, sharing pivot budget with artificial-basis cleanup.
        let mut pivots_left = max_pivots;
        let status = Self::simplex_loop(
            &mut rows,
            &mut basis,
            &mut obj,
            total_cols,
            &mut pivots_left,
            &mut limb_bytes,
            hooks,
        );
        match status {
            SimplexLoop::Optimal => {}
            SimplexLoop::Unbounded => {
                // Sum of non-negative artificials is bounded below by 0.
                unreachable!("Phase I objective cannot be unbounded below");
            }
            SimplexLoop::Budget => {
                drop(obj);
                drop(rows);
                drop(basis);
                hooks.release_to(entry_mark);
                return Err(LpStatus::Budget);
            }
            SimplexLoop::Stopped => {
                drop(obj);
                drop(rows);
                drop(basis);
                hooks.release_to(entry_mark);
                return Err(LpStatus::Stopped);
            }
        }

        // w* = -obj[total_cols]. Feasible iff w* == 0 (i.e. obj[total_cols] == 0).
        let feasible = obj[total_cols].is_zero();
        let obj_limbs: usize = obj.iter().map(Rat::heap_bytes).sum();
        drop(obj);
        limb_bytes = limb_bytes.saturating_sub(obj_limbs);
        hooks.release(obj_bytes.saturating_add(obj_limbs));
        if !feasible {
            drop(rows);
            drop(basis);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Infeasible);
        }

        // Drive any remaining degenerate artificial variables (with RHS == 0) out of the basis,
        // metering every cleanup pivot against `pivots_left` and polling `hooks`.
        let keep_bytes = m.saturating_mul(size_of::<bool>());
        if !hooks.take(keep_bytes) {
            drop(rows);
            drop(basis);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Stopped);
        }
        let mut keep_row = vec![true; m];
        for i in 0..m {
            if hooks.poll(1) {
                drop(keep_row);
                drop(rows);
                drop(basis);
                hooks.release_to(entry_mark);
                return Err(LpStatus::Stopped);
            }
            if basis[i] >= real_cols {
                if let Some(enter) = (0..real_cols).find(|&c| !rows[i][c].is_zero()) {
                    if pivots_left == 0 {
                        drop(keep_row);
                        drop(rows);
                        drop(basis);
                        hooks.release_to(entry_mark);
                        return Err(LpStatus::Budget);
                    }
                    pivots_left -= 1;
                    if !Self::pivot(
                        &mut rows,
                        None,
                        &mut basis,
                        i,
                        enter,
                        &mut limb_bytes,
                        hooks,
                    ) {
                        drop(keep_row);
                        drop(rows);
                        drop(basis);
                        hooks.release_to(entry_mark);
                        return Err(LpStatus::Stopped);
                    }
                } else {
                    // Redundant row `0 = 0` over real columns.
                    keep_row[i] = false;
                }
            }
        }

        // Compact out artificial columns and redundant rows.
        let kept_count = keep_row.iter().filter(|&&k| k).count();
        let clean_width = real_cols.saturating_add(1);
        let clean_bytes = kept_count
            .checked_mul(size_of::<Vec<Rat>>())
            .and_then(|a| {
                a.checked_add(
                    kept_count
                        .checked_mul(clean_width)?
                        .checked_mul(size_of::<Rat>())?,
                )
            })
            .and_then(|a| a.checked_add(kept_count.checked_mul(size_of::<usize>())?));
        let Some(clean_bytes) = clean_bytes else {
            drop(keep_row);
            drop(rows);
            drop(basis);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Stopped);
        };
        // Admit the clean buffers alongside the old buffers during compaction, plus cloned limbs.
        let mut clean_limbs = 0usize;
        for (i, row) in rows.iter().enumerate() {
            if keep_row[i] {
                for cell in &row[..real_cols] {
                    clean_limbs = clean_limbs.saturating_add(cell.heap_bytes());
                }
                clean_limbs = clean_limbs.saturating_add(row[total_cols].heap_bytes());
            }
        }
        if !hooks.take(clean_bytes.saturating_add(clean_limbs)) {
            drop(keep_row);
            drop(rows);
            drop(basis);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Stopped);
        }

        let mut clean_rows = Vec::with_capacity(kept_count);
        let mut clean_basis = Vec::with_capacity(kept_count);
        for (i, row) in rows.into_iter().enumerate() {
            if !keep_row[i] {
                continue;
            }
            let mut r = Vec::with_capacity(clean_width);
            r.extend_from_slice(&row[..real_cols]);
            r.push(row[total_cols].clone());
            clean_rows.push(r);
            clean_basis.push(basis[i]);
        }
        drop(keep_row);
        drop(basis);
        // Release the old Phase I buffers and keep only the compacted tableau charged.
        let tab = Self {
            nvars,
            real_cols,
            rows: clean_rows,
            basis: clean_basis,
        };
        let retained = tab.heap_bytes();
        hooks.release_to(entry_mark.saturating_add(retained));
        Ok(tab)
    }

    fn pivot(
        rows: &mut [Vec<Rat>],
        obj: Option<&mut [Rat]>,
        basis: &mut [usize],
        pivot_row: usize,
        pivot_col: usize,
        limb_bytes: &mut usize,
        hooks: &mut HookTracker<'_>,
    ) -> bool {
        let pval_heap = rows[pivot_row][pivot_col].heap_bytes();
        if pval_heap > 0 && !hooks.take(pval_heap) {
            return false;
        }
        let pval = rows[pivot_row][pivot_col].clone();
        debug_assert!(!pval.is_zero());
        if pval != Rat::ONE {
            for cell in &mut rows[pivot_row] {
                if !cell.is_zero() {
                    let op_scratch = cell.binop_scratch(&pval);
                    if !hooks.take(op_scratch) {
                        drop(pval);
                        hooks.release(pval_heap);
                        return false;
                    }
                    let old_h = cell.heap_bytes();
                    let next_val = &*cell / &pval;
                    let new_h = next_val.heap_bytes();
                    if new_h > old_h {
                        let delta = new_h - old_h;
                        if !hooks.take(delta) {
                            drop(next_val);
                            hooks.release(op_scratch);
                            drop(pval);
                            hooks.release(pval_heap);
                            return false;
                        }
                        *limb_bytes = limb_bytes.saturating_add(delta);
                        *cell = next_val;
                    } else {
                        *cell = next_val;
                        if old_h > new_h {
                            let back = old_h - new_h;
                            *limb_bytes = limb_bytes.saturating_sub(back);
                            hooks.release(back);
                        }
                    }
                    hooks.release(op_scratch);
                }
            }
        }
        drop(pval);
        hooks.release(pval_heap);

        let width = rows[pivot_row].len();
        let prow_limbs: usize = rows[pivot_row].iter().map(Rat::heap_bytes).sum();
        let prow_bytes = width
            .saturating_mul(size_of::<Rat>())
            .saturating_add(prow_limbs);
        if !hooks.take(prow_bytes) {
            return false;
        }
        let prow = rows[pivot_row].clone();

        for (i, row) in rows.iter_mut().enumerate() {
            if i.is_multiple_of(64) && hooks.poll(1) {
                drop(prow);
                hooks.release(prow_bytes);
                return false;
            }
            if i == pivot_row {
                continue;
            }
            if row[pivot_col].is_zero() {
                continue;
            }
            let f_heap = row[pivot_col].heap_bytes();
            if f_heap > 0 && !hooks.take(f_heap) {
                drop(prow);
                hooks.release(prow_bytes);
                return false;
            }
            let factor = row[pivot_col].clone();
            for c in 0..width {
                if !prow[c].is_zero() {
                    let op_scratch = row[c].mul_sub_scratch(&factor, &prow[c]);
                    if !hooks.take(op_scratch) {
                        drop(factor);
                        hooks.release(f_heap);
                        drop(prow);
                        hooks.release(prow_bytes);
                        return false;
                    }
                    let old_h = row[c].heap_bytes();
                    let delta = &factor * &prow[c];
                    let next_val = &row[c] - &delta;
                    drop(delta);
                    let new_h = next_val.heap_bytes();
                    if new_h > old_h {
                        let add = new_h - old_h;
                        if !hooks.take(add) {
                            drop(next_val);
                            hooks.release(op_scratch);
                            drop(factor);
                            hooks.release(f_heap);
                            drop(prow);
                            hooks.release(prow_bytes);
                            return false;
                        }
                        *limb_bytes = limb_bytes.saturating_add(add);
                    } else if old_h > new_h {
                        let back = old_h - new_h;
                        *limb_bytes = limb_bytes.saturating_sub(back);
                        hooks.release(back);
                    }
                    row[c] = next_val;
                    hooks.release(op_scratch);
                }
            }
            let old_p = row[pivot_col].heap_bytes();
            row[pivot_col] = Rat::ZERO;
            if old_p > 0 {
                *limb_bytes = limb_bytes.saturating_sub(old_p);
                hooks.release(old_p);
            }
            drop(factor);
            hooks.release(f_heap);
        }
        if let Some(obj_row) = obj
            && !obj_row[pivot_col].is_zero()
        {
            let f_heap = obj_row[pivot_col].heap_bytes();
            if f_heap > 0 && !hooks.take(f_heap) {
                drop(prow);
                hooks.release(prow_bytes);
                return false;
            }
            let factor = obj_row[pivot_col].clone();
            for c in 0..width {
                if !prow[c].is_zero() {
                    let op_scratch = obj_row[c].mul_sub_scratch(&factor, &prow[c]);
                    if !hooks.take(op_scratch) {
                        drop(factor);
                        hooks.release(f_heap);
                        drop(prow);
                        hooks.release(prow_bytes);
                        return false;
                    }
                    let old_h = obj_row[c].heap_bytes();
                    let delta = &factor * &prow[c];
                    let next_val = &obj_row[c] - &delta;
                    drop(delta);
                    let new_h = next_val.heap_bytes();
                    if new_h > old_h {
                        let add = new_h - old_h;
                        if !hooks.take(add) {
                            drop(next_val);
                            hooks.release(op_scratch);
                            drop(factor);
                            hooks.release(f_heap);
                            drop(prow);
                            hooks.release(prow_bytes);
                            return false;
                        }
                        *limb_bytes = limb_bytes.saturating_add(add);
                    } else if old_h > new_h {
                        let back = old_h - new_h;
                        *limb_bytes = limb_bytes.saturating_sub(back);
                        hooks.release(back);
                    }
                    obj_row[c] = next_val;
                    hooks.release(op_scratch);
                }
            }
            let old_p = obj_row[pivot_col].heap_bytes();
            obj_row[pivot_col] = Rat::ZERO;
            if old_p > 0 {
                *limb_bytes = limb_bytes.saturating_sub(old_p);
                hooks.release(old_p);
            }
            drop(factor);
            hooks.release(f_heap);
        }
        drop(prow);
        hooks.release(prow_bytes);
        basis[pivot_row] = pivot_col;
        true
    }

    fn simplex_loop(
        rows: &mut [Vec<Rat>],
        basis: &mut [usize],
        obj: &mut [Rat],
        ncols: usize,
        pivots_left: &mut usize,
        limb_bytes: &mut usize,
        hooks: &mut HookTracker<'_>,
    ) -> SimplexLoop {
        loop {
            if hooks.poll(1) {
                return SimplexLoop::Stopped;
            }
            // Bland's rule: first column with strictly negative reduced cost.
            let Some(enter) = (0..ncols).find(|&c| obj[c].is_neg()) else {
                return SimplexLoop::Optimal;
            };
            if *pivots_left == 0 {
                return SimplexLoop::Budget;
            }
            *pivots_left -= 1;
            // Minimum ratio test with Bland's tie-break (smallest basic variable index).
            let mut best: Option<(usize, Rat)> = None;
            let mut best_heap = 0usize;
            for (i, row) in rows.iter().enumerate() {
                if !row[enter].is_pos() {
                    continue;
                }
                let cmp_extra = best.as_ref().map_or(0, |(_, br)| {
                    row[ncols]
                        .binop_scratch(br)
                        .saturating_add(row[enter].binop_scratch(br))
                });
                let op_scratch = row[ncols]
                    .binop_scratch(&row[enter])
                    .saturating_add(cmp_extra);
                if !hooks.take(op_scratch) {
                    drop(best);
                    hooks.release(best_heap);
                    return SimplexLoop::Stopped;
                }
                let ratio = &row[ncols] / &row[enter];
                let replace = match &best {
                    None => true,
                    Some((bi, br)) => match ratio.cmp(br) {
                        Ordering::Less => true,
                        Ordering::Equal => basis[i] < basis[*bi],
                        Ordering::Greater => false,
                    },
                };
                if replace {
                    let new_h = ratio.heap_bytes();
                    if new_h > best_heap {
                        let add = new_h - best_heap;
                        if !hooks.take(add) {
                            drop(ratio);
                            hooks.release(op_scratch);
                            drop(best);
                            hooks.release(best_heap);
                            return SimplexLoop::Stopped;
                        }
                        best_heap = new_h;
                    } else if best_heap > new_h {
                        hooks.release(best_heap - new_h);
                        best_heap = new_h;
                    }
                    best = Some((i, ratio));
                } else {
                    drop(ratio);
                }
                hooks.release(op_scratch);
            }
            let leave = match best {
                Some((leave, r)) => {
                    drop(r);
                    hooks.release(best_heap);
                    leave
                }
                None => {
                    hooks.release(best_heap);
                    return SimplexLoop::Unbounded;
                }
            };
            if !Self::pivot(rows, Some(obj), basis, leave, enter, limb_bytes, hooks) {
                return SimplexLoop::Stopped;
            }
        }
    }

    /// Reads the current primal solution for the structural variables `0..nvars`.
    fn current_solution(&self, hooks: &mut HookTracker<'_>) -> Option<Vec<Rat>> {
        let mut need = self.nvars.checked_mul(size_of::<Rat>())?;
        for (i, &b) in self.basis.iter().enumerate() {
            if b < self.nvars {
                need = need.checked_add(self.rows[i][self.real_cols].heap_bytes())?;
            }
        }
        if !hooks.take(need) {
            return None;
        }
        let mut sol = vec![Rat::ZERO; self.nvars];
        for (i, &b) in self.basis.iter().enumerate() {
            if b < self.nvars {
                sol[b] = self.rows[i][self.real_cols].clone();
            }
        }
        Some(sol)
    }

    /// Runs Phase II minimization of `sum_{(v, c) in objective} c * x_v` starting from a clone
    /// of this feasible tableau (leaving `self` intact for repeated queries).
    fn minimize(
        &self,
        objective: &[(usize, i64)],
        max_pivots: usize,
        hooks: &mut HookTracker<'_>,
    ) -> LpStatus {
        if hooks.poll(1) {
            return LpStatus::Stopped;
        }
        if self.rows.is_empty() {
            // Unconstrained non-negative variables: unbounded if any coeff < 0, else 0.
            if objective.iter().any(|&(_, c)| c < 0) {
                return LpStatus::Unbounded;
            }
            return LpStatus::Optimal(Rat::ZERO);
        }
        let entry_mark = hooks.held();
        let width = self.real_cols.saturating_add(1);
        let obj_bytes = match width.checked_mul(size_of::<Rat>()) {
            Some(b) => b,
            None => return LpStatus::Stopped,
        };
        let clone_bytes = self.heap_bytes().saturating_add(obj_bytes);
        if !hooks.take(clone_bytes) {
            return LpStatus::Stopped;
        }
        let mut rows = self.rows.clone();
        let mut basis = self.basis.clone();
        let mut obj = vec![Rat::ZERO; width];
        let mut limb_bytes: usize = rows
            .iter()
            .flat_map(|r| r.iter())
            .map(Rat::heap_bytes)
            .sum();
        for &(v, c) in objective {
            debug_assert!(v < self.nvars);
            obj[v] = &obj[v] + &Rat::from_i128(i128::from(c));
        }
        // Eliminate basic variables from the objective row.
        for (i, &b) in basis.iter().enumerate() {
            if !obj[b].is_zero() {
                if hooks.poll(width) {
                    drop(obj);
                    drop(rows);
                    drop(basis);
                    hooks.release_to(entry_mark);
                    return LpStatus::Stopped;
                }
                let f_heap = obj[b].heap_bytes();
                if f_heap > 0 && !hooks.take(f_heap) {
                    drop(obj);
                    drop(rows);
                    drop(basis);
                    hooks.release_to(entry_mark);
                    return LpStatus::Stopped;
                }
                let factor = obj[b].clone();
                for (oc, rc) in obj.iter_mut().zip(rows[i].iter()) {
                    if !rc.is_zero() {
                        let op_scratch = oc.mul_sub_scratch(&factor, rc);
                        if !hooks.take(op_scratch) {
                            drop(factor);
                            drop(obj);
                            drop(rows);
                            drop(basis);
                            hooks.release_to(entry_mark);
                            return LpStatus::Stopped;
                        }
                        let old_h = oc.heap_bytes();
                        let delta = &factor * rc;
                        let next_val = &*oc - &delta;
                        drop(delta);
                        let new_h = next_val.heap_bytes();
                        if new_h > old_h {
                            let add = new_h - old_h;
                            if !hooks.take(add) {
                                drop(next_val);
                                hooks.release(op_scratch);
                                drop(factor);
                                drop(obj);
                                drop(rows);
                                drop(basis);
                                hooks.release_to(entry_mark);
                                return LpStatus::Stopped;
                            }
                            limb_bytes = limb_bytes.saturating_add(add);
                        } else if old_h > new_h {
                            let back = old_h - new_h;
                            limb_bytes = limb_bytes.saturating_sub(back);
                            hooks.release(back);
                        }
                        *oc = next_val;
                        hooks.release(op_scratch);
                    }
                }
                let old_b = obj[b].heap_bytes();
                obj[b] = Rat::ZERO;
                if old_b > 0 {
                    limb_bytes = limb_bytes.saturating_sub(old_b);
                    hooks.release(old_b);
                }
                drop(factor);
                hooks.release(f_heap);
            }
        }

        let mut pivots_left = max_pivots;
        let status = Self::simplex_loop(
            &mut rows,
            &mut basis,
            &mut obj,
            self.real_cols,
            &mut pivots_left,
            &mut limb_bytes,
            hooks,
        );
        let result = match status {
            SimplexLoop::Optimal => {
                let value = -&obj[self.real_cols];
                LpStatus::Optimal(value)
            }
            SimplexLoop::Unbounded => LpStatus::Unbounded,
            SimplexLoop::Budget => LpStatus::Budget,
            SimplexLoop::Stopped => LpStatus::Stopped,
        };
        drop(obj);
        drop(rows);
        drop(basis);
        hooks.release_to(entry_mark);
        result
    }
}

enum SimplexLoop {
    Optimal,
    Unbounded,
    Budget,
    Stopped,
}

enum PresolveOutcome {
    Sat,
    Unsat,
    NeedSimplex,
    Stopped,
}

/// Fast presolve for unit-coefficient (0-1) and general non-negative integer constraints.
fn quick_presolve(
    nvars: usize,
    constraints: &[LinConstraint],
    hooks: &mut HookTracker<'_>,
) -> PresolveOutcome {
    let entry_mark = hooks.held();
    let Some(bounds_bytes) = nvars
        .checked_mul(size_of::<u128>())
        .and_then(|b| b.checked_mul(2))
    else {
        return PresolveOutcome::Stopped;
    };
    if !hooks.take(bounds_bytes) {
        return PresolveOutcome::Stopped;
    }
    let mut lb = vec![0u128; nvars];
    let mut ub = vec![u128::MAX; nvars];

    // Single-variable and zero-RHS upper-bound propagation.
    for _pass in 0..4 {
        let mut changed = false;
        for (ci, c) in constraints.iter().enumerate() {
            if ci.is_multiple_of(64) && hooks.poll(1) {
                drop(lb);
                drop(ub);
                hooks.release_to(entry_mark);
                return PresolveOutcome::Stopped;
            }
            if c.terms.is_empty() {
                let holds = match c.sense {
                    Sense::Le => true,
                    Sense::Ge | Sense::Eq => c.rhs == 0,
                };
                if !holds {
                    drop(lb);
                    drop(ub);
                    hooks.release_to(entry_mark);
                    return PresolveOutcome::Unsat;
                }
                continue;
            }
            let all_unit_pos = c.terms.iter().all(|&(_, k)| k == 1);
            if !all_unit_pos {
                continue;
            }
            match c.sense {
                Sense::Le => {
                    let min_sum = c
                        .terms
                        .iter()
                        .fold(0u128, |acc, &(v, _)| acc.saturating_add(lb[v]));
                    if min_sum > c.rhs {
                        drop(lb);
                        drop(ub);
                        hooks.release_to(entry_mark);
                        return PresolveOutcome::Unsat;
                    }
                    // Each variable v <= rhs - sum_{w != v} lb[w].
                    for &(v, _) in &c.terms {
                        let others = min_sum - lb[v];
                        let cap = c.rhs.saturating_sub(others);
                        if cap < ub[v] {
                            ub[v] = cap;
                            changed = true;
                        }
                    }
                }
                Sense::Ge => {
                    let max_sum = c
                        .terms
                        .iter()
                        .fold(0u128, |acc, &(v, _)| acc.saturating_add(ub[v]));
                    if max_sum < c.rhs {
                        drop(lb);
                        drop(ub);
                        hooks.release_to(entry_mark);
                        return PresolveOutcome::Unsat;
                    }
                    if c.terms.len() == 1 {
                        let v = c.terms[0].0;
                        if c.rhs > lb[v] {
                            lb[v] = c.rhs;
                            changed = true;
                        }
                    }
                }
                Sense::Eq => {
                    let min_sum = c
                        .terms
                        .iter()
                        .fold(0u128, |acc, &(v, _)| acc.saturating_add(lb[v]));
                    let max_sum = c
                        .terms
                        .iter()
                        .fold(0u128, |acc, &(v, _)| acc.saturating_add(ub[v]));
                    if min_sum > c.rhs || max_sum < c.rhs {
                        drop(lb);
                        drop(ub);
                        hooks.release_to(entry_mark);
                        return PresolveOutcome::Unsat;
                    }
                    if c.terms.len() == 1 {
                        let v = c.terms[0].0;
                        if c.rhs > lb[v] {
                            lb[v] = c.rhs;
                            changed = true;
                        }
                        if c.rhs < ub[v] {
                            ub[v] = c.rhs;
                            changed = true;
                        }
                    } else if c.rhs == 0 {
                        for &(v, _) in &c.terms {
                            if ub[v] != 0 {
                                ub[v] = 0;
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        for v in 0..nvars {
            if lb[v] > ub[v] {
                drop(lb);
                drop(ub);
                hooks.release_to(entry_mark);
                return PresolveOutcome::Unsat;
            }
        }
        if !changed {
            break;
        }
    }
    let all_zero_ok = constraints.iter().all(|c| match c.sense {
        Sense::Le => true,
        Sense::Ge | Sense::Eq => c.rhs == 0,
    });
    drop(lb);
    drop(ub);
    hooks.release_to(entry_mark);
    if all_zero_ok {
        PresolveOutcome::Sat
    } else {
        PresolveOutcome::NeedSimplex
    }
}

/// Decides whether the non-negative integer linear system has a solution using
/// exact Phase I Simplex + Branch-and-Bound over fractional variables.
#[cfg(test)]
pub(crate) fn solve_ilp(
    nvars: usize,
    constraints: &[LinConstraint],
    budget: SolveBudget,
    stop: &dyn Fn() -> bool,
) -> IlpStatus {
    let mut stop_hooks = StopHooks(stop);
    let mut tracker = HookTracker::new(&mut stop_hooks);
    solve_ilp_tracked(nvars, constraints, budget, &mut tracker)
}

/// Decides integer linear feasibility while admitting all branch stack, tableau, and
/// exact-arithmetic memory through `hooks`.
pub(crate) fn solve_ilp_with_hooks(
    nvars: usize,
    constraints: &[LinConstraint],
    budget: SolveBudget,
    hooks: &mut dyn SolveHooks,
) -> IlpStatus {
    let mut tracker = HookTracker::new(hooks);
    solve_ilp_tracked(nvars, constraints, budget, &mut tracker)
}

fn solve_ilp_tracked(
    nvars: usize,
    constraints: &[LinConstraint],
    budget: SolveBudget,
    hooks: &mut HookTracker<'_>,
) -> IlpStatus {
    if hooks.poll(1) {
        return IlpStatus::Stopped;
    }
    let entry_mark = hooks.held();
    let int_sol_bytes = match nvars.checked_mul(size_of::<u128>()) {
        Some(b) => b,
        None => return IlpStatus::Stopped,
    };
    match quick_presolve(nvars, constraints, hooks) {
        PresolveOutcome::Sat => {
            if int_sol_bytes > 0 && !hooks.take(int_sol_bytes) {
                return IlpStatus::Stopped;
            }
            let out = vec![0; nvars];
            hooks.release_to(entry_mark);
            return IlpStatus::Sat(out);
        }
        PresolveOutcome::Unsat => return IlpStatus::Unsat,
        PresolveOutcome::Stopped => return IlpStatus::Stopped,
        PresolveOutcome::NeedSimplex => {}
    }

    if budget.max_bb_nodes == 0 {
        return IlpStatus::Budget;
    }

    let mut nodes_left = budget.max_bb_nodes;
    let init_bytes =
        lin_cons_bytes(constraints).saturating_add(size_of::<(Vec<LinConstraint>, usize)>());
    if !hooks.take(init_bytes) {
        return IlpStatus::Stopped;
    }
    let mut stack: Vec<(Vec<LinConstraint>, usize)> = Vec::with_capacity(1);
    stack.push((constraints.to_vec(), lin_cons_bytes(constraints)));
    let mut stack_cap_bytes = size_of::<(Vec<LinConstraint>, usize)>();
    let mut hit_budget = false;

    while let Some((cur, cur_bytes)) = stack.pop() {
        if hooks.poll(1) {
            drop(cur);
            drop(stack);
            hooks.release_to(entry_mark);
            return IlpStatus::Stopped;
        }
        if nodes_left == 0 {
            hit_budget = true;
            drop(cur);
            hooks.release(cur_bytes);
            break;
        }
        nodes_left -= 1;

        match quick_presolve(nvars, &cur, hooks) {
            PresolveOutcome::Unsat => {
                drop(cur);
                hooks.release(cur_bytes);
                continue;
            }
            PresolveOutcome::Stopped => {
                drop(cur);
                drop(stack);
                hooks.release_to(entry_mark);
                return IlpStatus::Stopped;
            }
            PresolveOutcome::Sat => {
                drop(cur);
                drop(stack);
                hooks.release_to(entry_mark);
                if int_sol_bytes > 0 && !hooks.take(int_sol_bytes) {
                    return IlpStatus::Stopped;
                }
                let out = vec![0; nvars];
                hooks.release_to(entry_mark);
                return IlpStatus::Sat(out);
            }
            PresolveOutcome::NeedSimplex => {}
        }

        let node_mark = hooks.held();
        let tab = match SimplexTableau::phase_one(nvars, &cur, budget.max_pivots, hooks) {
            Ok(tab) => tab,
            Err(LpStatus::Infeasible) => {
                hooks.release_to(node_mark);
                drop(cur);
                hooks.release(cur_bytes);
                continue;
            }
            Err(LpStatus::Stopped) => {
                drop(cur);
                drop(stack);
                hooks.release_to(entry_mark);
                return IlpStatus::Stopped;
            }
            Err(LpStatus::Budget) => {
                hit_budget = true;
                hooks.release_to(node_mark);
                drop(cur);
                hooks.release(cur_bytes);
                continue;
            }
            Err(LpStatus::Optimal(_) | LpStatus::Unbounded) => unreachable!(),
        };

        let Some(sol) = tab.current_solution(hooks) else {
            drop(tab);
            drop(cur);
            drop(stack);
            hooks.release_to(entry_mark);
            return IlpStatus::Stopped;
        };
        // Drop the simplex tableau immediately before branching so its bytes are freed
        // before child constraint copies are admitted.
        drop(tab);

        // Find the most fractional variable (closest to 0.5).
        let mut best_frac: Option<(usize, Rat)> = None;
        let mut best_frac_heap = 0usize;
        for (v, val) in sol.iter().enumerate() {
            if !val.is_int() {
                let cmp_extra = best_frac
                    .as_ref()
                    .map_or(0, |(_, bd)| val.binop_scratch(bd));
                let op_scratch = val.binop_scratch(&Rat::ONE).saturating_add(cmp_extra);
                if !hooks.take(op_scratch) {
                    drop(best_frac);
                    drop(sol);
                    drop(cur);
                    drop(stack);
                    hooks.release_to(entry_mark);
                    return IlpStatus::Stopped;
                }
                let d = val.frac_distance();
                let better = best_frac.as_ref().is_none_or(|(_, bd)| d > *bd);
                if better {
                    let new_h = d.heap_bytes();
                    if new_h > best_frac_heap {
                        if !hooks.take(new_h - best_frac_heap) {
                            drop(d);
                            hooks.release(op_scratch);
                            drop(best_frac);
                            drop(sol);
                            drop(cur);
                            drop(stack);
                            hooks.release_to(entry_mark);
                            return IlpStatus::Stopped;
                        }
                        best_frac_heap = new_h;
                    } else if best_frac_heap > new_h {
                        hooks.release(best_frac_heap - new_h);
                        best_frac_heap = new_h;
                    }
                    best_frac = Some((v, d));
                } else {
                    drop(d);
                }
                hooks.release(op_scratch);
            }
        }

        let Some((branch_var, _)) = best_frac else {
            // Every variable is a non-negative integer!
            // Drop `cur` and `stack` first so only `sol` + `int_sol` overlap, then admit
            // `int_sol` and integer-conversion temporaries before allocating.
            drop(cur);
            drop(stack);
            hooks.release_to(
                entry_mark.saturating_add(
                    sol.capacity()
                        .saturating_mul(size_of::<Rat>())
                        .saturating_add(sol.iter().map(Rat::heap_bytes).sum::<usize>()),
                ),
            );
            if int_sol_bytes > 0 && !hooks.take(int_sol_bytes) {
                drop(sol);
                hooks.release_to(entry_mark);
                return IlpStatus::Stopped;
            }
            let mut int_sol = Vec::with_capacity(nvars);
            for val in &sol {
                let op_scratch = val.binop_scratch(&Rat::ONE);
                if !hooks.take(op_scratch) {
                    drop(int_sol);
                    drop(sol);
                    hooks.release_to(entry_mark);
                    return IlpStatus::Stopped;
                }
                let u = val.floor_u128();
                hooks.release(op_scratch);
                let Some(u) = u else {
                    drop(int_sol);
                    drop(sol);
                    hooks.release_to(entry_mark);
                    return IlpStatus::Budget;
                };
                int_sol.push(u);
            }
            drop(sol);
            hooks.release_to(entry_mark);
            return IlpStatus::Sat(int_sol);
        };

        let op_scratch = sol[branch_var].binop_scratch(&Rat::ONE);
        if !hooks.take(op_scratch) {
            drop(best_frac);
            drop(sol);
            drop(cur);
            drop(stack);
            hooks.release_to(entry_mark);
            return IlpStatus::Stopped;
        }
        let fl = sol[branch_var].floor_u128();
        let ce = sol[branch_var].ceil_u128();
        hooks.release(op_scratch);
        drop(best_frac);
        drop(sol);
        hooks.release_to(node_mark);

        let (Some(fl), Some(ce)) = (fl, ce) else {
            hit_budget = true;
            drop(cur);
            hooks.release(cur_bytes);
            continue;
        };

        // Admit the sibling clone, the two added branch constraints, and any stack growth
        // (including Vec reallocation overlap and MIN_NON_ZERO_CAP = 4) BEFORE allocating them.
        let one_con_bytes = size_of::<LinConstraint>().saturating_add(size_of::<(usize, i64)>());
        let next_len = cur.len().saturating_add(1);
        let right_bytes = cur_bytes.saturating_add(one_con_bytes);
        let left_old_vec = cur.capacity().saturating_mul(size_of::<LinConstraint>());
        let left_grow_bytes = if cur.len() == cur.capacity() {
            let next_cap = cur.capacity().saturating_mul(2).max(4).max(next_len);
            next_cap
                .saturating_mul(size_of::<LinConstraint>())
                .saturating_add(size_of::<(usize, i64)>())
        } else {
            one_con_bytes
        };
        let stack_will_grow = stack.len().saturating_add(2) > stack.capacity();
        let stack_new_cap_bytes = if stack_will_grow {
            let next_cap = stack
                .capacity()
                .saturating_mul(2)
                .max(4)
                .max(stack.len().saturating_add(2));
            next_cap.saturating_mul(size_of::<(Vec<LinConstraint>, usize)>())
        } else {
            0
        };
        let branch_need = right_bytes
            .saturating_add(left_grow_bytes)
            .saturating_add(stack_new_cap_bytes);
        if !hooks.take(branch_need) {
            drop(cur);
            drop(stack);
            hooks.release_to(entry_mark);
            return IlpStatus::Stopped;
        }

        let mut right = Vec::with_capacity(next_len);
        right.extend(cur.iter().cloned());
        right.push(LinConstraint {
            terms: vec![(branch_var, 1)],
            sense: Sense::Ge,
            rhs: ce,
        });
        let left_did_realloc = cur.len() == cur.capacity();
        let mut left = cur;
        left.push(LinConstraint {
            terms: vec![(branch_var, 1)],
            sense: Sense::Le,
            rhs: fl,
        });
        let left_bytes = if left_did_realloc {
            hooks.release(left_old_vec);
            cur_bytes
                .saturating_sub(left_old_vec)
                .saturating_add(left_grow_bytes)
        } else {
            cur_bytes.saturating_add(left_grow_bytes)
        };
        stack.push((right, right_bytes));
        stack.push((left, left_bytes));
        if stack_will_grow {
            // Old stack buffer is freed after reallocation; keep only the new stack capacity charged.
            hooks.release(stack_cap_bytes);
            stack_cap_bytes = stack
                .capacity()
                .saturating_mul(size_of::<(Vec<LinConstraint>, usize)>());
            if stack_new_cap_bytes > stack_cap_bytes {
                hooks.release(stack_new_cap_bytes - stack_cap_bytes);
            }
        }
    }

    drop(stack);
    hooks.release_to(entry_mark);
    if hit_budget {
        IlpStatus::Budget
    } else {
        IlpStatus::Unsat
    }
}

enum LpMinResult {
    Val(u128),
    Budget,
    Stopped,
}

enum LpMaxResult {
    Finite(u128),
    Unbounded,
    Budget,
    Stopped,
}

/// Computes the exact LP minimum of `sum_{v in vars} x_v` over `tab`.
fn lp_min_unit_sum(
    tab: &SimplexTableau,
    vars: &[usize],
    max_pivots: usize,
    hooks: &mut HookTracker<'_>,
) -> LpMinResult {
    if vars.is_empty() {
        return LpMinResult::Val(0);
    }
    let obj_bytes = vars.len().saturating_mul(size_of::<(usize, i64)>());
    if !hooks.take(obj_bytes) {
        return LpMinResult::Stopped;
    }
    let obj: Vec<(usize, i64)> = vars.iter().map(|&v| (v, 1)).collect();
    let res = match tab.minimize(&obj, max_pivots, hooks) {
        LpStatus::Optimal(value) => {
            if value.is_neg() {
                LpMinResult::Val(0)
            } else {
                match value.ceil_u128() {
                    Some(v) => LpMinResult::Val(v),
                    None => LpMinResult::Budget,
                }
            }
        }
        LpStatus::Unbounded => LpMinResult::Val(0),
        LpStatus::Budget | LpStatus::Infeasible => LpMinResult::Budget,
        LpStatus::Stopped => LpMinResult::Stopped,
    };
    drop(obj);
    hooks.release(obj_bytes);
    res
}

/// Computes the exact LP maximum of `sum_{v in vars} x_v` over `tab`.
fn lp_max_unit_sum(
    tab: &SimplexTableau,
    vars: &[usize],
    max_pivots: usize,
    hooks: &mut HookTracker<'_>,
) -> LpMaxResult {
    if vars.is_empty() {
        return LpMaxResult::Finite(0);
    }
    let obj_bytes = vars.len().saturating_mul(size_of::<(usize, i64)>());
    if !hooks.take(obj_bytes) {
        return LpMaxResult::Stopped;
    }
    let obj: Vec<(usize, i64)> = vars.iter().map(|&v| (v, -1)).collect();
    let res = match tab.minimize(&obj, max_pivots, hooks) {
        LpStatus::Optimal(value) => {
            let max_val = -&value;
            if max_val.is_neg() {
                LpMaxResult::Finite(0)
            } else {
                match max_val.floor_u128() {
                    Some(v) => LpMaxResult::Finite(v),
                    None => LpMaxResult::Budget,
                }
            }
        }
        LpStatus::Unbounded => LpMaxResult::Unbounded,
        LpStatus::Budget | LpStatus::Infeasible => LpMaxResult::Budget,
        LpStatus::Stopped => LpMaxResult::Stopped,
    };
    drop(obj);
    hooks.release(obj_bytes);
    res
}

// ============================================================================
// Qualified Cardinality Restriction (QCR) Venn-Region Encoding & Solver
// ============================================================================

/// Exact Boolean filler expression over interned concept atoms.
///
/// Every atom `u32` identifies a semantic concept (either a named class `Ex` or a
/// structurally interned subexpression) so that two occurrences of the same atom
/// denote the exact same set of domain elements in every interpretation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FillerExpr {
    Top,
    Bot,
    Atom(u32),
    Not(Box<FillerExpr>),
    And(Box<[FillerExpr]>),
    Or(Box<[FillerExpr]>),
}

impl FillerExpr {
    pub(crate) fn and(mut parts: Vec<FillerExpr>) -> FillerExpr {
        let mut flat = Vec::with_capacity(parts.len());
        for p in parts.drain(..) {
            match p {
                FillerExpr::Bot => return FillerExpr::Bot,
                FillerExpr::Top => {}
                FillerExpr::And(inner) => flat.extend(inner.into_vec()),
                other => flat.push(other),
            }
        }
        flat.sort_by(|a, b| a.cmp_key(b));
        flat.dedup();
        match flat.len() {
            0 => FillerExpr::Top,
            1 => flat.pop().unwrap(),
            _ => FillerExpr::And(flat.into_boxed_slice()),
        }
    }

    pub(crate) fn or(mut parts: Vec<FillerExpr>) -> FillerExpr {
        let mut flat = Vec::with_capacity(parts.len());
        for p in parts.drain(..) {
            match p {
                FillerExpr::Top => return FillerExpr::Top,
                FillerExpr::Bot => {}
                FillerExpr::Or(inner) => flat.extend(inner.into_vec()),
                other => flat.push(other),
            }
        }
        flat.sort_by(|a, b| a.cmp_key(b));
        flat.dedup();
        match flat.len() {
            0 => FillerExpr::Bot,
            1 => flat.pop().unwrap(),
            _ => FillerExpr::Or(flat.into_boxed_slice()),
        }
    }

    pub(crate) fn not(inner: FillerExpr) -> FillerExpr {
        match inner {
            FillerExpr::Top => FillerExpr::Bot,
            FillerExpr::Bot => FillerExpr::Top,
            FillerExpr::Not(x) => *x,
            other => FillerExpr::Not(Box::new(other)),
        }
    }

    fn cmp_key(&self, other: &Self) -> Ordering {
        let tag = |e: &Self| match e {
            Self::Top => 0u8,
            Self::Bot => 1,
            Self::Atom(_) => 2,
            Self::Not(_) => 3,
            Self::And(_) => 4,
            Self::Or(_) => 5,
        };
        match tag(self).cmp(&tag(other)) {
            Ordering::Equal => match (self, other) {
                (Self::Atom(a), Self::Atom(b)) => a.cmp(b),
                (Self::Not(a), Self::Not(b)) => a.cmp_key(b),
                (Self::And(a), Self::And(b)) | (Self::Or(a), Self::Or(b)) => {
                    for (x, y) in a.iter().zip(b.iter()) {
                        let o = x.cmp_key(y);
                        if o != Ordering::Equal {
                            return o;
                        }
                    }
                    a.len().cmp(&b.len())
                }
                _ => Ordering::Equal,
            },
            ord => ord,
        }
    }

    pub(crate) fn collect_atoms(&self, out: &mut Vec<u32>) {
        match self {
            FillerExpr::Top | FillerExpr::Bot => {}
            FillerExpr::Atom(a) => out.push(*a),
            FillerExpr::Not(x) => x.collect_atoms(out),
            FillerExpr::And(xs) | FillerExpr::Or(xs) => {
                for x in xs {
                    x.collect_atoms(out);
                }
            }
        }
    }

    /// Evaluates this filler expression under a truth assignment `mask` where bit `local_idx`
    /// gives the truth value of the concept atom mapped to `local_idx`.
    fn eval(&self, atom_to_bit: &FxHashMap<u32, u32>, mask: u64) -> bool {
        match self {
            FillerExpr::Top => true,
            FillerExpr::Bot => false,
            FillerExpr::Atom(a) => {
                let bit = atom_to_bit[a];
                (mask >> bit) & 1 != 0
            }
            FillerExpr::Not(x) => !x.eval(atom_to_bit, mask),
            FillerExpr::And(xs) => xs.iter().all(|x| x.eval(atom_to_bit, mask)),
            FillerExpr::Or(xs) => xs.iter().any(|x| x.eval(atom_to_bit, mask)),
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        match self {
            FillerExpr::Top | FillerExpr::Bot | FillerExpr::Atom(_) => 0,
            FillerExpr::Not(x) => size_of::<FillerExpr>().saturating_add(x.bytes()),
            FillerExpr::And(xs) | FillerExpr::Or(xs) => xs
                .len()
                .saturating_mul(size_of::<FillerExpr>())
                .saturating_add(xs.iter().map(Self::bytes).sum()),
        }
    }
}

/// Kind of cardinality constraint on a role and filler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CardKind {
    Min,
    Max,
}

/// One active cardinality premise on an element: `≥ n role.filler` or `≤ n role.filler`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CardConstraint {
    pub(crate) role: Role,
    pub(crate) filler: FillerExpr,
    pub(crate) kind: CardKind,
    pub(crate) n: u64,
}

/// Target cardinality condition to test for forced entailment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardQuery {
    /// Entails `≥ n role.filler` (e.g. negative `ObjectMinCardinality`, or `∃r.F` with `n = 1`).
    AtLeast {
        role: Role,
        filler: FillerExpr,
        n: u64,
    },
    /// Entails `≤ n role.filler` (e.g. negative `ObjectMaxCardinality`, or `∀r.¬F` with `n = 0`).
    AtMost {
        role: Role,
        filler: FillerExpr,
        n: u64,
    },
    /// Entails `= n role.filler` (both `≥ n` and `≤ n`).
    Exact {
        role: Role,
        filler: FillerExpr,
        n: u64,
    },
}

impl CardQuery {
    pub(crate) fn role(&self) -> Role {
        match self {
            Self::AtLeast { role, .. } | Self::AtMost { role, .. } | Self::Exact { role, .. } => {
                *role
            }
        }
    }

    pub(crate) fn filler(&self) -> &FillerExpr {
        match self {
            Self::AtLeast { filler, .. }
            | Self::AtMost { filler, .. }
            | Self::Exact { filler, .. } => filler,
        }
    }
}

/// Background TBox / RBox knowledge used to prune impossible Venn regions.
#[derive(Clone, Debug, Default)]
pub(crate) struct QcrBackground {
    /// For each role `r`, all superroles `s` with `r ⊑ s` (including `r` itself).
    pub(crate) role_supers: FxHashMap<Role, Vec<Role>>,
    /// Pairs of disjoint roles `(r, s)` (symmetric, closed under subroles).
    pub(crate) role_disjoint: Vec<(Role, Role)>,
    /// Role ranges `(r, D)`: every `r`-filler satisfies `D`.
    pub(crate) role_ranges: Vec<(Role, FillerExpr)>,
    /// Atom subsumptions `(a, b)`: every element in `a` is in `b` (`a ⊑ b`).
    pub(crate) atom_subs: Vec<(u32, u32)>,
    /// Disjoint sets of atoms: at most one atom in each set can hold simultaneously.
    pub(crate) atom_disjoint: Vec<Vec<u32>>,
    /// Propositional clauses `(body, head)` over atoms: if all `body` hold, some `head` holds.
    pub(crate) atom_clauses: Vec<(Vec<u32>, Vec<u32>)>,
    /// Optional finite cardinality upper bounds `(atom, max_instances)` (e.g. nominal sets).
    pub(crate) atom_caps: Vec<(u32, u64)>,
    /// True if TBox propositional projection hit a structural limit and dropped clauses.
    pub(crate) projection_incomplete: bool,
}

impl QcrBackground {
    pub(crate) fn bytes_poll<E>(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<usize, E> {
        let mut total =
            hash_table_bytes(self.role_supers.capacity(), size_of::<(Role, Vec<Role>)>())
                .saturating_add(
                    self.role_disjoint
                        .capacity()
                        .saturating_mul(size_of::<(Role, Role)>()),
                )
                .saturating_add(
                    self.role_ranges
                        .capacity()
                        .saturating_mul(size_of::<(Role, FillerExpr)>()),
                )
                .saturating_add(
                    self.atom_subs
                        .capacity()
                        .saturating_mul(size_of::<(u32, u32)>()),
                )
                .saturating_add(
                    self.atom_disjoint
                        .capacity()
                        .saturating_mul(size_of::<Vec<u32>>()),
                )
                .saturating_add(
                    self.atom_clauses
                        .capacity()
                        .saturating_mul(size_of::<(Vec<u32>, Vec<u32>)>()),
                )
                .saturating_add(
                    self.atom_caps
                        .capacity()
                        .saturating_mul(size_of::<(u32, u64)>()),
                );
        for v in self.role_supers.values() {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<Role>()));
        }
        for (_, expr) in &self.role_ranges {
            tick(1)?;
            total = total.saturating_add(expr.bytes());
        }
        for s in &self.atom_disjoint {
            tick(1)?;
            total = total.saturating_add(s.capacity().saturating_mul(size_of::<u32>()));
        }
        for (b, h) in &self.atom_clauses {
            tick(1)?;
            total = total
                .saturating_add(b.capacity().saturating_mul(size_of::<u32>()))
                .saturating_add(h.capacity().saturating_mul(size_of::<u32>()));
        }
        Ok(total)
    }

    pub(crate) fn logical_bytes(&self) -> usize {
        self.role_supers
            .values()
            .map(|v| size_of::<(Role, Vec<Role>)>() + v.len() * size_of::<Role>())
            .sum::<usize>()
            + self.role_disjoint.len() * size_of::<(Role, Role)>()
            + self
                .role_ranges
                .iter()
                .map(|(_, e)| size_of::<(Role, FillerExpr)>() + e.bytes())
                .sum::<usize>()
            + self.atom_subs.len() * size_of::<(u32, u32)>()
            + self
                .atom_disjoint
                .iter()
                .map(|s| size_of::<Vec<u32>>() + s.len() * size_of::<u32>())
                .sum::<usize>()
            + self
                .atom_clauses
                .iter()
                .map(|(b, h)| size_of::<(Vec<u32>, Vec<u32>)>() + (b.len() + h.len()) * 4)
                .sum::<usize>()
            + self.atom_caps.len() * size_of::<(u32, u64)>()
    }
}

/// Reason why a QCR solve could not certify complete resolution of all components/queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QcrIncomplete {
    /// Stopped by external stop signal, Tier D work meter, or memory admission refusal.
    Stopped,
    /// Exhausted a structural or numerical budget (roles, atoms, regions, pivots, B&B nodes,
    /// propositional projection, or unchecked high-arity overlap).
    Budget,
}

impl QcrIncomplete {
    fn merge(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(Self::Stopped), _) | (_, Some(Self::Stopped)) => Some(Self::Stopped),
            (Some(Self::Budget), _) | (_, Some(Self::Budget)) => Some(Self::Budget),
            (None, None) => None,
        }
    }
}

/// Result of solving a local QCR system at a context / node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QcrOutcome {
    /// The active cardinality constraints are unsatisfiable (clash / `⊥`).
    Unsat,
    /// Satisfiable (or partially solved); every index in `entailed` is soundly proved.
    /// `forced_overlap_disjs` lists sound disjunctions of covered overlap existentials such
    /// that every feasible integer model requires at least one existential from each group.
    /// When `incomplete` is `Some(reason)`, at least one component or query was not
    /// completely decided due to cancellation/memory (`Stopped`) or a budget limit (`Budget`).
    Sat {
        entailed: Vec<usize>,
        forced_overlap_disjs: Vec<Vec<Ex>>,
        incomplete: Option<QcrIncomplete>,
    },
}

/// Known self-loop neighbor `x` itself, which must simultaneously satisfy all `roles`
/// and `filler` as one neighbor in the region model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForcedSelf {
    pub(crate) roles: Vec<Role>,
    pub(crate) filler: FillerExpr,
}

/// Weighted witness in a pairwise-distinct clique (all items in the same clique cannot alias
/// to the same domain element).
pub(crate) type DistinctItem = (Role, FillerExpr, u64);

/// Additional context passed from Tier D saturation into [`solve_qcr_with_hooks`].
#[derive(Clone, Copy, Default)]
pub(crate) struct QcrExtra<'a> {
    pub(crate) forced_self: Option<&'a ForcedSelf>,
    /// When `Some`, lists `(role, sorted_atoms, exist_ex)` subsets that have pre-interned
    /// existential feedback checks.
    pub(crate) covered_overlaps: Option<&'a [(Role, Vec<u32>, Ex)]>,
    /// Already-active unit `Ex` atoms in the current context (overlaps whose existential is
    /// already active do not need to be re-emitted).
    pub(crate) already_active_ex: Option<&'a super::saturate::Subs>,
    /// Cross-bucket cliques of provably distinct ordinary/rooted witnesses enforced via
    /// Hall's subset lower bounds (`∑_{v ∈ ⋃_{i ∈ S} V_i} x_v ≥ ∑_{i ∈ S} w_i`).
    pub(crate) distinct_cliques: &'a [Vec<DistinctItem>],
    /// Whether to run the overlap soundness & forced-disjunction check (needed when a compact
    /// minimum coexists with an explicit or intrinsic upper bound).
    pub(crate) verify_overlaps: bool,
}

/// Computes the transitive closure of `bg.role_supers` starting from `r` (always sorted,
/// always containing `r`).
fn closed_role_supers(r: Role, bg: &QcrBackground) -> Vec<Role> {
    let mut out = vec![r];
    let mut stack = vec![r];
    while let Some(u) = stack.pop() {
        if let Some(sups) = bg.role_supers.get(&u) {
            for &s in sups {
                if !out.contains(&s) {
                    out.push(s);
                    stack.push(s);
                }
            }
        }
    }
    out.sort_unstable();
    out
}

/// Returns `true` if any superrole in `sa` is declared disjoint from any superrole in `sb`.
fn supers_disjoint(sa: &[Role], sb: &[Role], bg: &QcrBackground) -> bool {
    bg.role_disjoint.iter().any(|&(p, q)| {
        (sa.binary_search(&p).is_ok() && sb.binary_search(&q).is_ok())
            || (sa.binary_search(&q).is_ok() && sb.binary_search(&p).is_ok())
    })
}

/// Solves a local system of qualified cardinality restrictions over disjoint Venn regions.
///
/// Partitions active constraints into connected role components so independent roles never
/// multiply each other's region counts.
#[cfg(test)]
pub(crate) fn solve_qcr(
    constraints: &[CardConstraint],
    queries: &[CardQuery],
    bg: &QcrBackground,
    budget: SolveBudget,
    stop: &dyn Fn() -> bool,
) -> QcrOutcome {
    let mut stop_hooks = StopHooks(stop);
    solve_qcr_with_hooks(
        constraints,
        queries,
        bg,
        budget,
        QcrExtra::default(),
        &mut stop_hooks,
    )
}

/// Solves a local QCR system with full scoped memory admission, work metering,
/// self-neighbor modeling, and overlap-coverage checking.
pub(crate) fn solve_qcr_with_hooks(
    constraints: &[CardConstraint],
    queries: &[CardQuery],
    bg: &QcrBackground,
    budget: SolveBudget,
    extra: QcrExtra<'_>,
    hooks: &mut dyn SolveHooks,
) -> QcrOutcome {
    let mut tracker = HookTracker::new(hooks);
    solve_qcr_tracked(constraints, queries, bg, budget, extra, &mut tracker)
}

fn solve_qcr_tracked(
    constraints: &[CardConstraint],
    queries: &[CardQuery],
    bg: &QcrBackground,
    budget: SolveBudget,
    extra: QcrExtra<'_>,
    hooks: &mut HookTracker<'_>,
) -> QcrOutcome {
    let empty_sat = |incomplete: Option<QcrIncomplete>| QcrOutcome::Sat {
        entailed: Vec::new(),
        forced_overlap_disjs: Vec::new(),
        incomplete,
    };
    if hooks.poll(1) {
        return empty_sat(Some(QcrIncomplete::Stopped));
    }
    let entry_mark = hooks.held();
    let base_incomplete = if bg.projection_incomplete {
        Some(QcrIncomplete::Budget)
    } else {
        None
    };

    if constraints.is_empty() && extra.forced_self.is_none() && extra.distinct_cliques.is_empty() {
        // Without active constraints, check only trivial queries (e.g., `≥ 0`, `≤ m r.⊥`).
        let mut entailed = Vec::new();
        for (qi, q) in queries.iter().enumerate() {
            match q {
                CardQuery::AtLeast { n: 0, .. } => entailed.push(qi),
                CardQuery::AtMost {
                    filler: FillerExpr::Bot,
                    ..
                } => entailed.push(qi),
                CardQuery::Exact {
                    filler: FillerExpr::Bot,
                    n: 0,
                    ..
                } => entailed.push(qi),
                _ => {}
            }
        }
        return QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs: Vec::new(),
            incomplete: base_incomplete,
        };
    }

    // Collect all roles present in active constraints, forced self-neighbor, and distinct cliques.
    let clique_roles_len: usize = extra.distinct_cliques.iter().map(Vec::len).sum();
    let role_cap = constraints
        .len()
        .saturating_add(extra.forced_self.map_or(0, |s| s.roles.len()))
        .saturating_add(clique_roles_len);
    if !hooks.take(role_cap.saturating_mul(size_of::<Role>())) {
        return empty_sat(Some(QcrIncomplete::Stopped));
    }
    let mut active_roles: Vec<Role> = Vec::with_capacity(role_cap);
    for c in constraints {
        active_roles.push(c.role);
    }
    if let Some(fs) = extra.forced_self {
        active_roles.extend(fs.roles.iter().copied());
    }
    for clq in extra.distinct_cliques {
        for (r, _, _) in clq {
            active_roles.push(*r);
        }
    }
    active_roles.sort_unstable();
    active_roles.dedup();

    // Precompute closed superroles for every active role (and query role).
    let cache_cap = active_roles.len().saturating_add(queries.len());
    if !hooks.take(hash_table_bytes(cache_cap, size_of::<(Role, Vec<Role>)>())) {
        hooks.release_to(entry_mark);
        return empty_sat(Some(QcrIncomplete::Stopped));
    }
    let mut role_supers_cache: FxHashMap<Role, Vec<Role>> =
        FxHashMap::with_capacity_and_hasher(cache_cap, Default::default());
    for &r in &active_roles {
        let est = bg
            .role_supers
            .get(&r)
            .map_or(1, |s| s.len().saturating_add(1))
            .max(4)
            .saturating_mul(size_of::<Role>());
        if !hooks.take(est) {
            hooks.release_to(entry_mark);
            return empty_sat(Some(QcrIncomplete::Stopped));
        }
        let sups = closed_role_supers(r, bg);
        let actual = sups.capacity().saturating_mul(size_of::<Role>());
        if actual > est {
            if !hooks.take(actual - est) {
                drop(sups);
                hooks.release_to(entry_mark);
                return empty_sat(Some(QcrIncomplete::Stopped));
            }
        } else if est > actual {
            hooks.release(est - actual);
        }
        role_supers_cache.insert(r, sups);
    }
    for q in queries {
        let qr = q.role();
        if let std::collections::hash_map::Entry::Vacant(e) = role_supers_cache.entry(qr) {
            let est = bg
                .role_supers
                .get(&qr)
                .map_or(1, |s| s.len().saturating_add(1))
                .max(4)
                .saturating_mul(size_of::<Role>());
            if !hooks.take(est) {
                hooks.release_to(entry_mark);
                return empty_sat(Some(QcrIncomplete::Stopped));
            }
            let sups = closed_role_supers(qr, bg);
            let actual = sups.capacity().saturating_mul(size_of::<Role>());
            if actual > est {
                if !hooks.take(actual - est) {
                    drop(sups);
                    hooks.release_to(entry_mark);
                    return empty_sat(Some(QcrIncomplete::Stopped));
                }
            } else if est > actual {
                hooks.release(est - actual);
            }
            e.insert(sups);
        }
    }

    let related = |a: Role, b: Role| -> bool {
        if a == b {
            return true;
        }
        let sa = role_supers_cache[&a].as_slice();
        let sb = role_supers_cache[&b].as_slice();
        if sa.binary_search(&b).is_ok() || sb.binary_search(&a).is_ok() {
            return true;
        }
        // Two roles sharing a common superrole or inheriting mutually disjoint superroles interact.
        for &s in sa {
            if sb.binary_search(&s).is_ok() {
                return true;
            }
        }
        if supers_disjoint(sa, sb, bg) {
            return true;
        }
        extra
            .distinct_cliques
            .iter()
            .any(|clq| clq.iter().any(|(r, _, _)| *r == a) && clq.iter().any(|(r, _, _)| *r == b))
    };

    // Build connected components over active roles linked by subrole, inherited disjointness,
    // simultaneous presence in `forced_self`, or shared distinctness cliques.
    let comp_meta_bytes = hash_table_bytes(active_roles.len(), size_of::<(Role, usize)>())
        .saturating_add(
            active_roles
                .len()
                .max(4)
                .saturating_mul(size_of::<Vec<Role>>()),
        )
        .saturating_add(
            active_roles
                .len()
                .max(4)
                .saturating_mul(size_of::<Role>())
                .saturating_mul(2),
        );
    if !hooks.take(comp_meta_bytes) {
        hooks.release_to(entry_mark);
        return empty_sat(Some(QcrIncomplete::Stopped));
    }
    let mut role_to_comp: FxHashMap<Role, usize> =
        FxHashMap::with_capacity_and_hasher(active_roles.len(), Default::default());
    let mut comp_roles: Vec<Vec<Role>> = Vec::with_capacity(active_roles.len());
    let self_roles_slice = extra.forced_self.map_or(&[][..], |fs| fs.roles.as_slice());

    for &r in &active_roles {
        if role_to_comp.contains_key(&r) {
            continue;
        }
        let cid = comp_roles.len();
        let mut stack = vec![r];
        let mut members = Vec::with_capacity(1);
        role_to_comp.insert(r, cid);
        while let Some(u) = stack.pop() {
            if hooks.poll(1) {
                hooks.release_to(entry_mark);
                return empty_sat(Some(QcrIncomplete::Stopped));
            }
            members.push(u);
            let u_in_self = self_roles_slice.contains(&u);
            for &v in &active_roles {
                if !role_to_comp.contains_key(&v)
                    && (related(u, v) || (u_in_self && self_roles_slice.contains(&v)))
                {
                    role_to_comp.insert(v, cid);
                    stack.push(v);
                }
            }
        }
        members.sort_unstable();
        comp_roles.push(members);
    }

    // Group constraints, distinct cliques, and queries by component.
    let ncomp = comp_roles.len();
    let group_bytes = ncomp
        .saturating_mul(
            size_of::<Vec<&CardConstraint>>().saturating_add(size_of::<Vec<(usize, &CardQuery)>>()),
        )
        .saturating_add(
            constraints
                .len()
                .max(ncomp.saturating_mul(4))
                .saturating_mul(size_of::<&CardConstraint>()),
        )
        .saturating_add(
            queries
                .len()
                .max(if queries.is_empty() {
                    0
                } else {
                    ncomp.saturating_mul(4)
                })
                .saturating_mul(size_of::<(usize, &CardQuery)>()),
        )
        .saturating_add(queries.len().saturating_mul(size_of::<usize>()));
    if !hooks.take(group_bytes) {
        hooks.release_to(entry_mark);
        return empty_sat(Some(QcrIncomplete::Stopped));
    }
    let mut comp_cons: Vec<Vec<&CardConstraint>> = vec![Vec::new(); ncomp];
    for c in constraints {
        let cid = role_to_comp[&c.role];
        comp_cons[cid].push(c);
    }
    let self_cid = extra
        .forced_self
        .and_then(|fs| fs.roles.first().and_then(|r| role_to_comp.get(r).copied()));

    let mut comp_queries: Vec<Vec<(usize, &CardQuery)>> = vec![Vec::new(); ncomp];
    let mut unmatched_queries: Vec<usize> = Vec::new();
    for (qi, q) in queries.iter().enumerate() {
        let qr = q.role();
        if let Some(&cid) = role_to_comp.get(&qr) {
            comp_queries[cid].push((qi, q));
        } else {
            let mut matching_cids = Vec::new();
            for (cid, members) in comp_roles.iter().enumerate() {
                if members.iter().any(|&m| related(m, qr)) {
                    matching_cids.push(cid);
                }
            }
            if !matching_cids.is_empty() {
                comp_queries[matching_cids[0]].push((qi, q));
            } else {
                unmatched_queries.push(qi);
            }
        }
    }

    let mut all_entailed = Vec::new();
    let mut all_forced_overlaps: Vec<Vec<Ex>> = Vec::new();
    for qi in unmatched_queries {
        match &queries[qi] {
            CardQuery::AtLeast { n: 0, .. } => all_entailed.push(qi),
            CardQuery::AtMost {
                filler: FillerExpr::Bot,
                ..
            } => all_entailed.push(qi),
            CardQuery::Exact {
                filler: FillerExpr::Bot,
                n: 0,
                ..
            } => all_entailed.push(qi),
            _ => {}
        }
    }

    let mut overall_incomplete = base_incomplete;
    for cid in 0..ncomp {
        if hooks.poll(1) {
            overall_incomplete =
                QcrIncomplete::merge(overall_incomplete, Some(QcrIncomplete::Stopped));
            break;
        }
        let comp_self = if self_cid == Some(cid) {
            extra.forced_self
        } else {
            None
        };
        let comp_extra = QcrExtra {
            forced_self: comp_self,
            covered_overlaps: extra.covered_overlaps,
            already_active_ex: extra.already_active_ex,
            distinct_cliques: extra.distinct_cliques,
            verify_overlaps: extra.verify_overlaps,
        };
        match solve_component(
            &comp_roles[cid],
            &comp_cons[cid],
            &comp_queries[cid],
            bg,
            budget,
            comp_extra,
            hooks,
        ) {
            QcrOutcome::Unsat => {
                hooks.release_to(entry_mark);
                return QcrOutcome::Unsat;
            }
            QcrOutcome::Sat {
                entailed,
                forced_overlap_disjs,
                incomplete,
            } => {
                all_entailed.extend(entailed);
                all_forced_overlaps.extend(forced_overlap_disjs);
                overall_incomplete = QcrIncomplete::merge(overall_incomplete, incomplete);
                if overall_incomplete == Some(QcrIncomplete::Stopped) {
                    break;
                }
            }
        }
    }

    drop(comp_queries);
    drop(comp_cons);
    drop(comp_roles);
    drop(role_to_comp);
    drop(role_supers_cache);
    drop(active_roles);
    hooks.release_to(entry_mark);
    all_entailed.sort_unstable();
    all_entailed.dedup();
    all_forced_overlaps.sort_unstable();
    all_forced_overlaps.dedup();
    QcrOutcome::Sat {
        entailed: all_entailed,
        forced_overlap_disjs: all_forced_overlaps,
        incomplete: overall_incomplete,
    }
}

/// Builds local role masks for `roles`, respecting transitive superrole closure and
/// inherited superrole disjointness (including self-disjoint roles `(i, i)`).
enum RoleMaskBuild {
    Ok {
        role_idx: FxHashMap<Role, usize>,
        role_masks: Vec<u64>,
        comp_ranges: Vec<(usize, usize)>,
    },
    Budget,
    Stopped,
}

fn build_role_masks(
    roles: &[Role],
    bg: &QcrBackground,
    budget: SolveBudget,
    hooks: &mut HookTracker<'_>,
) -> RoleMaskBuild {
    if roles.len() > budget.max_roles.min(63) {
        return RoleMaskBuild::Budget;
    }
    let nr = roles.len();
    let role_meta_bytes = hash_table_bytes(nr, size_of::<(Role, usize)>())
        .saturating_add(nr.saturating_mul(size_of::<Vec<Role>>()))
        .saturating_add(nr.saturating_mul(size_of::<u64>()))
        .saturating_add(
            roles
                .iter()
                .map(|r| {
                    bg.role_supers
                        .get(r)
                        .map_or(4, |s| s.len().max(4))
                        .saturating_mul(size_of::<Role>())
                })
                .sum::<usize>(),
        );
    if !hooks.take(role_meta_bytes) {
        return RoleMaskBuild::Stopped;
    }
    let role_idx: FxHashMap<Role, usize> = roles.iter().enumerate().map(|(i, &r)| (r, i)).collect();

    // Closed superroles per local role (including superroles outside `roles` for disjointness).
    let full_supers: Vec<Vec<Role>> = roles.iter().map(|&r| closed_role_supers(r, bg)).collect();

    // Upward closure bitmasks within `roles`.
    let mut role_up = vec![0u64; nr];
    for (i, sups) in full_supers.iter().enumerate() {
        role_up[i] = 1u64 << i;
        for &s in sups {
            if let Some(&j) = role_idx.get(&s) {
                role_up[i] |= 1u64 << j;
            }
        }
    }

    // Disjoint role pairs within `roles`, inheriting disjointness from ALL superroles
    // (including `i == j` when a single role inherits two mutually disjoint superroles!).
    let mut local_rdis: Vec<(usize, usize)> = Vec::new();
    for i in 0..nr {
        for j in i..nr {
            if supers_disjoint(&full_supers[i], &full_supers[j], bg) {
                if local_rdis.len() == local_rdis.capacity() {
                    let grow = local_rdis
                        .capacity()
                        .saturating_mul(2)
                        .max(4)
                        .saturating_mul(size_of::<(usize, usize)>());
                    if !hooks.take(grow) {
                        return RoleMaskBuild::Stopped;
                    }
                }
                local_rdis.push((i, j));
            }
        }
    }

    // Enumerate nonempty upward-closed, disjointness-consistent role subsets.
    let mut role_masks: Vec<u64> = Vec::new();
    let rec_roles = |mask: u64| -> bool {
        if mask == 0 {
            return true;
        }
        for (i, &up_i) in role_up.iter().enumerate() {
            if (mask >> i) & 1 != 0 && (mask & up_i) != up_i {
                return false;
            }
        }
        for &(a, b) in &local_rdis {
            if (mask >> a) & 1 != 0 && (mask >> b) & 1 != 0 {
                return false;
            }
        }
        true
    };
    let max_mask = 1u64 << nr;
    for m in 1u64..max_mask {
        if m.is_multiple_of(64) && hooks.poll(1) {
            return RoleMaskBuild::Stopped;
        }
        if rec_roles(m) {
            if role_masks.len() == role_masks.capacity() {
                let grow = role_masks
                    .capacity()
                    .saturating_mul(2)
                    .max(4)
                    .saturating_mul(size_of::<u64>());
                if !hooks.take(grow) {
                    return RoleMaskBuild::Stopped;
                }
            }
            role_masks.push(m);
            if role_masks.len() > budget.max_regions {
                return RoleMaskBuild::Budget;
            }
        }
    }

    // Collect indices into `bg.role_ranges` that apply to any role in `roles`.
    let mut comp_ranges: Vec<(usize, usize)> = Vec::new();
    for (range_idx, (rr, _)) in bg.role_ranges.iter().enumerate() {
        for (ri, sups) in full_supers.iter().enumerate() {
            if sups.binary_search(rr).is_ok() {
                comp_ranges.push((ri, range_idx));
            }
        }
    }

    RoleMaskBuild::Ok {
        role_idx,
        role_masks,
        comp_ranges,
    }
}

/// Collects sorted deduplicated concept atoms appearing in `cons`, `forced_self`,
/// `distinct_cliques`, `comp_ranges`, and optional `queries`.
fn collect_local_atoms(
    roles: &[Role],
    cons: &[&CardConstraint],
    forced_self: Option<&ForcedSelf>,
    distinct_cliques: &[Vec<DistinctItem>],
    comp_ranges: &[(usize, usize)],
    queries: &[(usize, &CardQuery)],
    bg: &QcrBackground,
) -> Vec<u32> {
    let mut atoms: Vec<u32> = Vec::new();
    for c in cons {
        c.filler.collect_atoms(&mut atoms);
    }
    if let Some(fs) = forced_self {
        fs.filler.collect_atoms(&mut atoms);
    }
    for clq in distinct_cliques {
        if clq.iter().all(|(r, _, _)| roles.binary_search(r).is_ok()) {
            for (_, f, _) in clq {
                f.collect_atoms(&mut atoms);
            }
        }
    }
    for &(_, ridx) in comp_ranges {
        bg.role_ranges[ridx].1.collect_atoms(&mut atoms);
    }
    for &(_, q) in queries {
        q.filler().collect_atoms(&mut atoms);
    }
    atoms.sort_unstable();
    atoms.dedup();
    atoms
}

fn solve_component(
    core_roles: &[Role],
    cons: &[&CardConstraint],
    queries: &[(usize, &CardQuery)],
    bg: &QcrBackground,
    budget: SolveBudget,
    extra: QcrExtra<'_>,
    hooks: &mut HookTracker<'_>,
) -> QcrOutcome {
    let entry_mark = hooks.held();

    // Build combined role list (core roles + any extra roles only mentioned in queries).
    let mut all_roles = core_roles.to_vec();
    let mut queries_add_roles = false;
    for &(_, q) in queries {
        if all_roles.binary_search(&q.role()).is_err() {
            all_roles.push(q.role());
            all_roles.sort_unstable();
            queries_add_roles = true;
        }
    }

    // Fast path: if there are no queries, just solve core directly.
    if queries.is_empty() {
        let out = solve_role_set(core_roles, cons, &[], bg, budget, extra, hooks);
        hooks.release_to(entry_mark);
        return out;
    }

    // Check whether queries introduce extra atoms or roles beyond the core constraints.
    let mut core_only_atoms = Vec::new();
    for c in cons {
        c.filler.collect_atoms(&mut core_only_atoms);
    }
    if let Some(fs) = extra.forced_self {
        fs.filler.collect_atoms(&mut core_only_atoms);
    }
    for clq in extra.distinct_cliques {
        if clq
            .iter()
            .all(|(r, _, _)| core_roles.binary_search(r).is_ok())
        {
            for (_, f, _) in clq {
                f.collect_atoms(&mut core_only_atoms);
            }
        }
    }
    core_only_atoms.sort_unstable();
    core_only_atoms.dedup();

    let mut query_atoms = Vec::new();
    for &(_, q) in queries {
        q.filler().collect_atoms(&mut query_atoms);
    }
    query_atoms.sort_unstable();
    query_atoms.dedup();
    let queries_add_atoms = query_atoms
        .iter()
        .any(|a| core_only_atoms.binary_search(a).is_err());

    if !queries_add_roles && !queries_add_atoms {
        let out = solve_role_set(&all_roles, cons, queries, bg, budget, extra, hooks);
        hooks.release_to(entry_mark);
        return out;
    }

    // Queries add extra roles or atoms: first check core feasibility on `core_roles` alone!
    // This guarantees a core clash is ALWAYS detected on the minimal core (even if queries
    // would push the combined region count over `max_regions`), and also checks overlap coverage.
    let core_out = solve_role_set(core_roles, cons, &[], bg, budget, extra, hooks);
    hooks.release_to(entry_mark);
    let (core_forced_overlaps, core_incomplete) = match core_out {
        QcrOutcome::Unsat => return QcrOutcome::Unsat,
        QcrOutcome::Sat {
            forced_overlap_disjs,
            incomplete: Some(QcrIncomplete::Stopped),
            ..
        } => {
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs,
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
        QcrOutcome::Sat {
            forced_overlap_disjs,
            incomplete,
            ..
        } => (forced_overlap_disjs, incomplete),
    };

    // Core is feasible (or core itself hit budget). Try combined solve with all queries at once
    // if combined role/atom counts are within budget; if combined hits region/atom/role budget,
    // evaluate each query separately against the core!
    let query_extra = QcrExtra {
        forced_self: extra.forced_self,
        covered_overlaps: None,
        already_active_ex: None,
        distinct_cliques: extra.distinct_cliques,
        verify_overlaps: false,
    };
    let combined = solve_role_set(&all_roles, cons, queries, bg, budget, query_extra, hooks);
    hooks.release_to(entry_mark);
    match combined {
        QcrOutcome::Unsat => return QcrOutcome::Unsat,
        QcrOutcome::Sat {
            entailed,
            incomplete: None,
            ..
        } => {
            return QcrOutcome::Sat {
                entailed,
                forced_overlap_disjs: core_forced_overlaps,
                incomplete: core_incomplete,
            };
        }
        QcrOutcome::Sat {
            entailed,
            incomplete: Some(QcrIncomplete::Stopped),
            ..
        } => {
            return QcrOutcome::Sat {
                entailed,
                forced_overlap_disjs: core_forced_overlaps,
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
        QcrOutcome::Sat {
            incomplete: Some(QcrIncomplete::Budget),
            ..
        } => {}
    }

    let mut all_entailed = Vec::new();
    let mut inc = core_incomplete;
    for &(qi, q) in queries {
        if hooks.poll(1) {
            inc = QcrIncomplete::merge(inc, Some(QcrIncomplete::Stopped));
            break;
        }
        let mut q_roles = core_roles.to_vec();
        if q_roles.binary_search(&q.role()).is_err() {
            q_roles.push(q.role());
            q_roles.sort_unstable();
        }
        let single_out = solve_role_set(&q_roles, cons, &[(qi, q)], bg, budget, query_extra, hooks);
        hooks.release_to(entry_mark);
        match single_out {
            QcrOutcome::Unsat => return QcrOutcome::Unsat,
            QcrOutcome::Sat {
                entailed,
                incomplete,
                ..
            } => {
                all_entailed.extend(entailed);
                inc = QcrIncomplete::merge(inc, incomplete);
                if inc == Some(QcrIncomplete::Stopped) {
                    break;
                }
            }
        }
    }
    QcrOutcome::Sat {
        entailed: all_entailed,
        forced_overlap_disjs: core_forced_overlaps,
        incomplete: inc,
    }
}

fn solve_role_set(
    roles: &[Role],
    cons: &[&CardConstraint],
    queries: &[(usize, &CardQuery)],
    bg: &QcrBackground,
    budget: SolveBudget,
    extra: QcrExtra<'_>,
    hooks: &mut HookTracker<'_>,
) -> QcrOutcome {
    let entry_mark = hooks.held();
    let (role_idx, role_masks, comp_ranges) = match build_role_masks(roles, bg, budget, hooks) {
        RoleMaskBuild::Ok {
            role_idx,
            role_masks,
            comp_ranges,
        } => (role_idx, role_masks, comp_ranges),
        RoleMaskBuild::Budget => {
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Budget),
            };
        }
        RoleMaskBuild::Stopped => {
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
    };

    let atoms = collect_local_atoms(
        roles,
        cons,
        extra.forced_self,
        extra.distinct_cliques,
        &comp_ranges,
        queries,
        bg,
    );
    if atoms.len() > budget.max_atoms.min(63) {
        hooks.release_to(entry_mark);
        return QcrOutcome::Sat {
            entailed: Vec::new(),
            forced_overlap_disjs: Vec::new(),
            incomplete: Some(QcrIncomplete::Budget),
        };
    }

    let out = solve_component_with_atoms(
        roles,
        &role_idx,
        &role_masks,
        &comp_ranges,
        &atoms,
        cons,
        queries,
        bg,
        budget,
        extra,
        hooks,
    );
    hooks.release_to(entry_mark);
    out
}

enum EnumMasksResult {
    Ok,
    Budget,
    Stopped,
}

type PropClause = (Vec<u32>, Vec<u32>);

enum DpOp {
    Tick(usize),
    Admit(usize, bool),
}

/// Bounded Davis-Putnam propositional variable elimination.
///
/// Eliminates variables not in `keep` while preserving exact propositional satisfiability over
/// `keep`. Returns `(projected_clauses, incomplete)` where `incomplete` is `true` if a
/// structural limit prevented eliminating some intermediate variables.
fn project_clauses_dp<E>(
    raw_clauses: Vec<PropClause>,
    keep: &FxHashSet<u32>,
    markers: Option<&FxHashSet<u32>>,
    max_clauses: usize,
    max_steps: usize,
    op: &mut impl FnMut(DpOp) -> Result<(), E>,
) -> Result<(Vec<PropClause>, bool), E> {
    let mut clauses: Vec<(Vec<u32>, Vec<u32>)> = Vec::new();
    let mut live_bytes = 0usize;

    let clause_bytes = |b: &[u32], h: &[u32]| -> usize {
        size_of::<(Vec<u32>, Vec<u32>)>()
            .saturating_add(b.len().saturating_mul(size_of::<u32>()))
            .saturating_add(h.len().saturating_mul(size_of::<u32>()))
    };

    // Normalize and drop tautologies.
    for (mut b, mut h) in raw_clauses {
        op(DpOp::Tick(1))?;
        b.sort_unstable();
        b.dedup();
        h.sort_unstable();
        h.dedup();
        if b.iter().any(|x| h.binary_search(x).is_ok()) {
            continue;
        }
        let cb = clause_bytes(&b, &h);
        op(DpOp::Admit(cb, true))?;
        live_bytes = live_bytes.saturating_add(cb);
        clauses.push((b, h));
    }
    clauses.sort_unstable();
    clauses.dedup();

    // Keep only clauses in the undirected connected component of `keep` (unrelated TBox
    // clauses cannot constrain truth assignments over `keep`, except empty clauses).
    let mut relevant_vars: FxHashSet<u32> = keep.clone();
    let mut adj: FxHashMap<u32, Vec<usize>> = FxHashMap::default();
    for (ci, (b, h)) in clauses.iter().enumerate() {
        op(DpOp::Tick(1))?;
        for &v in b.iter().chain(h.iter()) {
            adj.entry(v).or_default().push(ci);
        }
    }
    let mut queue: Vec<u32> = keep.iter().copied().collect();
    let mut keep_clause = vec![false; clauses.len()];
    for (ci, (b, h)) in clauses.iter().enumerate() {
        if b.is_empty() && h.is_empty() {
            keep_clause[ci] = true;
        }
    }
    while let Some(v) = queue.pop() {
        op(DpOp::Tick(1))?;
        if let Some(cids) = adj.get(&v) {
            for &ci in cids {
                if !keep_clause[ci] {
                    keep_clause[ci] = true;
                    let (b, h) = &clauses[ci];
                    for &u in b.iter().chain(h.iter()) {
                        if relevant_vars.insert(u) {
                            queue.push(u);
                        }
                    }
                }
            }
        }
    }
    drop(adj);
    drop(relevant_vars);
    let mut filtered = Vec::new();
    for (ci, cl) in clauses.into_iter().enumerate() {
        if keep_clause[ci] {
            filtered.push(cl);
        }
    }
    clauses = filtered;

    let mut steps = 0usize;
    let mut incomplete = false;

    loop {
        op(DpOp::Tick(1))?;
        let mut pos_cnt: FxHashMap<u32, usize> = FxHashMap::default();
        let mut neg_cnt: FxHashMap<u32, usize> = FxHashMap::default();
        let mut elim_vars: FxHashSet<u32> = FxHashSet::default();
        for (b, h) in &clauses {
            op(DpOp::Tick(b.len().saturating_add(h.len()).max(1)))?;
            for &v in b {
                if !keep.contains(&v) {
                    *neg_cnt.entry(v).or_default() += 1;
                    elim_vars.insert(v);
                }
            }
            for &v in h {
                if !keep.contains(&v) {
                    *pos_cnt.entry(v).or_default() += 1;
                    elim_vars.insert(v);
                }
            }
        }
        if elim_vars.is_empty() {
            break;
        }

        // First eliminate all pure literals (variables appearing only positively or only negatively).
        let mut pure: FxHashSet<u32> = FxHashSet::default();
        for &v in &elim_vars {
            op(DpOp::Tick(1))?;
            let p = pos_cnt.get(&v).copied().unwrap_or(0);
            let n = neg_cnt.get(&v).copied().unwrap_or(0);
            if p == 0 || n == 0 {
                pure.insert(v);
            }
        }
        if !pure.is_empty() {
            let mut next_clauses = Vec::with_capacity(clauses.len());
            for (b, h) in clauses {
                op(DpOp::Tick(b.len().saturating_add(h.len()).max(1)))?;
                if !b.iter().any(|v| pure.contains(v)) && !h.iter().any(|v| pure.contains(v)) {
                    next_clauses.push((b, h));
                }
            }
            clauses = next_clauses;
            continue;
        }

        // Pick the non-keep variable minimizing resolution fill-in `pos * neg`.
        let Some((&best_v, best_cost)) = elim_vars
            .iter()
            .map(|v| {
                let p = pos_cnt.get(v).copied().unwrap_or(0);
                let n = neg_cnt.get(v).copied().unwrap_or(0);
                (v, p.saturating_mul(n))
            })
            .min_by_key(|&(v, cost)| (cost, *v))
        else {
            break;
        };

        if best_cost > 256
            || steps.saturating_add(best_cost) > max_steps
            || clauses.len() > max_clauses
        {
            incomplete = true;
            break;
        }

        let mut pos_list = Vec::new();
        let mut neg_list = Vec::new();
        let mut rest = Vec::with_capacity(clauses.len());
        for (b, h) in clauses {
            if h.binary_search(&best_v).is_ok() {
                pos_list.push((b, h));
            } else if b.binary_search(&best_v).is_ok() {
                neg_list.push((b, h));
            } else {
                rest.push((b, h));
            }
        }

        for (pb, ph) in &pos_list {
            for (nb, nh) in &neg_list {
                steps += 1;
                op(DpOp::Tick(1))?;
                let mut rb = Vec::with_capacity(pb.len() + nb.len());
                for &x in pb {
                    rb.push(x);
                }
                for &x in nb {
                    if x != best_v {
                        rb.push(x);
                    }
                }
                let mut rh = Vec::with_capacity(ph.len() + nh.len());
                for &x in ph {
                    if x != best_v {
                        rh.push(x);
                    }
                }
                for &x in nh {
                    rh.push(x);
                }
                rb.sort_unstable();
                rb.dedup();
                rh.sort_unstable();
                rh.dedup();
                if rb.iter().any(|x| rh.binary_search(x).is_ok()) {
                    continue;
                }
                if let Some(ms) = markers {
                    let mut mcount = 0usize;
                    for &v in rb.iter().chain(rh.iter()) {
                        if ms.contains(&v) {
                            mcount += 1;
                            if mcount >= 2 {
                                break;
                            }
                        }
                    }
                    if mcount >= 2 {
                        continue;
                    }
                }
                let cb = clause_bytes(&rb, &rh);
                op(DpOp::Admit(cb, true))?;
                live_bytes = live_bytes.saturating_add(cb);
                rest.push((rb, rh));
                if rest.len() > max_clauses {
                    incomplete = true;
                    break;
                }
            }
            if incomplete {
                break;
            }
        }
        rest.sort_unstable();
        rest.dedup();
        clauses = rest;
        if incomplete {
            break;
        }
    }

    // Keep only clauses whose variables all lie inside `keep`.
    clauses
        .retain(|(b, h)| b.iter().all(|v| keep.contains(v)) && h.iter().all(|v| keep.contains(v)));
    op(DpOp::Admit(live_bytes, false))?;
    Ok((clauses, incomplete))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueryProof {
    Entailed,
    NotEntailed,
    Incomplete(QcrIncomplete),
}

#[allow(clippy::too_many_arguments)]
fn prove_at_least(
    nvars: usize,
    lin_cons: &[LinConstraint],
    sat_witness: &[u128],
    tab: &SimplexTableau,
    vars: &[usize],
    target: u128,
    budget: SolveBudget,
    hooks: &mut HookTracker<'_>,
) -> QueryProof {
    if target == 0 {
        return QueryProof::Entailed;
    }
    if vars.is_empty() {
        return QueryProof::NotEntailed;
    }
    // Fast exact integer counterexample check using the feasible witness from step 1.
    let w_sum = vars
        .iter()
        .fold(0u128, |acc, &v| acc.saturating_add(sat_witness[v]));
    if w_sum < target {
        return QueryProof::NotEntailed;
    }
    match lp_min_unit_sum(tab, vars, budget.max_pivots, hooks) {
        LpMinResult::Val(lb) if lb >= target => QueryProof::Entailed,
        LpMinResult::Stopped => QueryProof::Incomplete(QcrIncomplete::Stopped),
        LpMinResult::Val(_) | LpMinResult::Budget => {
            // Regardless of LP integrality gap (even > 1) or LP pivot budget, test integer
            // counterexample feasibility: `sum(vars) >= target` iff `sum(vars) <= target - 1`
            // is ILP-UNSAT.
            let check_bytes = lin_cons_bytes(lin_cons)
                .saturating_add(size_of::<LinConstraint>())
                .saturating_add(vars.len().saturating_mul(size_of::<(usize, i64)>()));
            let mark = hooks.held();
            if !hooks.take(check_bytes) {
                return QueryProof::Incomplete(QcrIncomplete::Stopped);
            }
            let mut check = Vec::with_capacity(lin_cons.len() + 1);
            check.extend(lin_cons.iter().cloned());
            check.push(LinConstraint::unit_sum(vars, Sense::Le, target - 1));
            let res = match solve_ilp_tracked(nvars, &check, budget, hooks) {
                IlpStatus::Unsat => QueryProof::Entailed,
                IlpStatus::Sat(_) => QueryProof::NotEntailed,
                IlpStatus::Budget => QueryProof::Incomplete(QcrIncomplete::Budget),
                IlpStatus::Stopped => QueryProof::Incomplete(QcrIncomplete::Stopped),
            };
            drop(check);
            hooks.release_to(mark);
            res
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn prove_at_most(
    nvars: usize,
    lin_cons: &[LinConstraint],
    sat_witness: &[u128],
    tab: &SimplexTableau,
    vars: &[usize],
    target: u128,
    budget: SolveBudget,
    hooks: &mut HookTracker<'_>,
) -> QueryProof {
    if vars.is_empty() || target == u128::MAX {
        return QueryProof::Entailed;
    }
    // Fast exact integer counterexample check using the feasible witness from step 1.
    let w_sum = vars
        .iter()
        .fold(0u128, |acc, &v| acc.saturating_add(sat_witness[v]));
    if w_sum > target {
        return QueryProof::NotEntailed;
    }
    match lp_max_unit_sum(tab, vars, budget.max_pivots, hooks) {
        LpMaxResult::Finite(ub) if ub <= target => QueryProof::Entailed,
        LpMaxResult::Stopped => QueryProof::Incomplete(QcrIncomplete::Stopped),
        LpMaxResult::Finite(_) | LpMaxResult::Unbounded | LpMaxResult::Budget => {
            // Test integer counterexample feasibility: `sum(vars) <= target` iff
            // `sum(vars) >= target + 1` is ILP-UNSAT.
            let check_bytes = lin_cons_bytes(lin_cons)
                .saturating_add(size_of::<LinConstraint>())
                .saturating_add(vars.len().saturating_mul(size_of::<(usize, i64)>()));
            let mark = hooks.held();
            if !hooks.take(check_bytes) {
                return QueryProof::Incomplete(QcrIncomplete::Stopped);
            }
            let mut check = Vec::with_capacity(lin_cons.len() + 1);
            check.extend(lin_cons.iter().cloned());
            check.push(LinConstraint::unit_sum(vars, Sense::Ge, target + 1));
            let res = match solve_ilp_tracked(nvars, &check, budget, hooks) {
                IlpStatus::Unsat => QueryProof::Entailed,
                IlpStatus::Sat(_) => QueryProof::NotEntailed,
                IlpStatus::Budget => QueryProof::Incomplete(QcrIncomplete::Budget),
                IlpStatus::Stopped => QueryProof::Incomplete(QcrIncomplete::Stopped),
            };
            drop(check);
            hooks.release_to(mark);
            res
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn solve_component_with_atoms(
    roles: &[Role],
    role_idx: &FxHashMap<Role, usize>,
    role_masks: &[u64],
    comp_ranges: &[(usize, usize)],
    atoms: &[u32],
    cons: &[&CardConstraint],
    queries: &[(usize, &CardQuery)],
    bg: &QcrBackground,
    budget: SolveBudget,
    extra: QcrExtra<'_>,
    hooks: &mut HookTracker<'_>,
) -> QcrOutcome {
    let entry_mark = hooks.held();
    let na = atoms.len();
    let atom_to_bit: FxHashMap<u32, u32> = atoms
        .iter()
        .enumerate()
        .map(|(i, &a)| (a, i as u32))
        .collect();

    // Project background concept constraints onto the local atom bits `0..na`.
    let mut local_subs: Vec<(u32, u32)> = Vec::new();
    for &(a, b) in &bg.atom_subs {
        if let (Some(&ba), Some(&bb)) = (atom_to_bit.get(&a), atom_to_bit.get(&b))
            && ba != bb
        {
            local_subs.push((ba, bb));
        }
    }
    let mut local_disj: Vec<u64> = Vec::new();
    for set in &bg.atom_disjoint {
        let mut bits = 0u64;
        for a in set {
            if let Some(&ba) = atom_to_bit.get(a) {
                bits |= 1u64 << ba;
            }
        }
        if bits.count_ones() >= 2 {
            local_disj.push(bits);
        }
    }

    // Check if any `bg.atom_clauses` mentions atoms outside `atoms` (tracked intermediates).
    let needs_local_dp = bg.atom_clauses.iter().any(|(body, head)| {
        let touches_local = body
            .iter()
            .chain(head.iter())
            .any(|a| atom_to_bit.contains_key(a));
        let has_outside = body
            .iter()
            .chain(head.iter())
            .any(|a| !atom_to_bit.contains_key(a));
        touches_local && has_outside
    });

    let mut local_clauses: Vec<(u64, u64)> = Vec::new();
    let mut local_incomplete: Option<QcrIncomplete> = None;

    if needs_local_dp {
        let keep_set: FxHashSet<u32> = atoms.iter().copied().collect();
        let mut raw: Vec<(Vec<u32>, Vec<u32>)> = Vec::new();
        for &(a, b) in &bg.atom_subs {
            raw.push((vec![a], vec![b]));
        }
        for set in &bg.atom_disjoint {
            for i in 0..set.len() {
                for j in (i + 1)..set.len() {
                    raw.push((vec![set[i], set[j]], Vec::new()));
                }
            }
        }
        raw.extend(bg.atom_clauses.iter().cloned());
        let dp_res = project_clauses_dp(raw, &keep_set, None, 256, 2048, &mut |op| match op {
            DpOp::Tick(u) => {
                if hooks.poll(u) {
                    Err(())
                } else {
                    Ok(())
                }
            }
            DpOp::Admit(bytes, grow) => {
                if grow {
                    if hooks.take(bytes) { Ok(()) } else { Err(()) }
                } else {
                    hooks.release(bytes);
                    Ok(())
                }
            }
        });
        match dp_res {
            Err(()) => {
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
            Ok((projected, dp_inc)) => {
                if dp_inc {
                    local_incomplete = Some(QcrIncomplete::Budget);
                }
                for (body, head) in projected {
                    let mut bmask = 0u64;
                    let mut hmask = 0u64;
                    for a in body {
                        bmask |= 1u64 << atom_to_bit[&a];
                    }
                    for a in head {
                        hmask |= 1u64 << atom_to_bit[&a];
                    }
                    local_clauses.push((bmask, hmask));
                }
            }
        }
    } else {
        for (body, head) in &bg.atom_clauses {
            let mut bmask = 0u64;
            let mut hmask = 0u64;
            let mut ok = true;
            for a in body {
                if let Some(&ba) = atom_to_bit.get(a) {
                    bmask |= 1u64 << ba;
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            for a in head {
                if let Some(&ba) = atom_to_bit.get(a) {
                    hmask |= 1u64 << ba;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                local_clauses.push((bmask, hmask));
            }
        }
    }

    // Enumerate valid concept truth assignments with early pruning.
    let mut concept_masks: Vec<u64> = Vec::new();
    match enumerate_concept_masks(
        na,
        &local_subs,
        &local_disj,
        &local_clauses,
        budget.max_regions,
        hooks,
        &mut concept_masks,
    ) {
        EnumMasksResult::Ok => {}
        EnumMasksResult::Budget => {
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Budget),
            };
        }
        EnumMasksResult::Stopped => {
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
    }

    // Combine `(role_mask, concept_mask)` into surviving Venn regions, filtering by ranges
    // and zero upper bounds (`≤ 0 r.F`, including `∀r.G`).
    let mut zero_cons: Vec<(usize, &FillerExpr)> = Vec::new();
    for c in cons {
        if c.kind == CardKind::Max && c.n == 0 {
            zero_cons.push((role_idx[&c.role], &c.filler));
        }
    }

    let mut regions: Vec<(u64, u64)> = Vec::new();
    let mut pair_steps = 0usize;
    for &rm in role_masks {
        for &cm in &concept_masks {
            pair_steps += 1;
            if pair_steps.is_multiple_of(64) && hooks.poll(1) {
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
            // Check role ranges: if role `ri` is in `rm`, range `expr` must hold on `cm`.
            let range_ok = comp_ranges.iter().all(|&(ri, ridx)| {
                (rm >> ri) & 1 == 0 || bg.role_ranges[ridx].1.eval(&atom_to_bit, cm)
            });
            if !range_ok {
                continue;
            }
            // Check `≤ 0 r.F` constraints: if `ri` is in `rm` and `F` holds on `cm`, region count is forced 0.
            let zeroed = zero_cons
                .iter()
                .any(|&(ri, expr)| (rm >> ri) & 1 != 0 && expr.eval(&atom_to_bit, cm));
            if zeroed {
                continue;
            }
            if regions.len() == regions.capacity() {
                let grow = regions
                    .capacity()
                    .saturating_mul(2)
                    .max(4)
                    .saturating_mul(size_of::<(u64, u64)>());
                if !hooks.take(grow) {
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
            }
            regions.push((rm, cm));
            if regions.len() > budget.max_regions {
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Budget),
                };
            }
        }
    }

    let nvars = regions.len();
    let matching_vars = |role: Role, filler: &FillerExpr| -> Vec<usize> {
        let ri = role_idx[&role];
        let mut vars = Vec::new();
        for (vi, &(rm, cm)) in regions.iter().enumerate() {
            if (rm >> ri) & 1 != 0 && filler.eval(&atom_to_bit, cm) {
                vars.push(vi);
            }
        }
        vars
    };

    // Build linear constraints over `x_0..x_{nvars-1} >= 0`, coalescing tight `(min, max)`
    // bounds on identical variable sets into a single `Sense::Eq` row (e.g. `=n R.C`),
    // admitting staging maps/lists BEFORE allocating and dropping them before releasing credit.
    let staging_mark = hooks.held();
    let stage_est = cons
        .len()
        .saturating_add(bg.atom_caps.len())
        .saturating_add(1);
    let stage_init_bytes = hash_table_bytes(stage_est, size_of::<(Vec<usize>, (u128, u128))>())
        .saturating_add(stage_est.saturating_mul(size_of::<Vec<usize>>()));
    if !hooks.take(stage_init_bytes) {
        hooks.release_to(entry_mark);
        return QcrOutcome::Sat {
            entailed: Vec::new(),
            forced_overlap_disjs: Vec::new(),
            incomplete: Some(QcrIncomplete::Stopped),
        };
    }
    let mut bounds_by_vars: FxHashMap<Vec<usize>, (u128, u128)> = FxHashMap::default();
    let mut var_order: Vec<Vec<usize>> = Vec::with_capacity(stage_est);
    let mut bounds_cap = 0usize;

    let record_bound = |vars: Vec<usize>,
                        is_min: bool,
                        bound: u128,
                        bounds_by_vars: &mut FxHashMap<Vec<usize>, (u128, u128)>,
                        var_order: &mut Vec<Vec<usize>>,
                        bounds_cap: &mut usize,
                        hooks: &mut HookTracker<'_>|
     -> bool {
        if let Some(entry) = bounds_by_vars.get_mut(&vars) {
            if is_min {
                entry.0 = entry.0.max(bound);
            } else {
                entry.1 = entry.1.min(bound);
            }
            return true;
        }
        let key_bytes = vars
            .len()
            .saturating_mul(size_of::<usize>())
            .saturating_mul(2);
        let order_grow = if var_order.len() == var_order.capacity() {
            var_order
                .capacity()
                .saturating_mul(2)
                .max(4)
                .saturating_mul(size_of::<Vec<usize>>())
        } else {
            0
        };
        let next_map_cap = bounds_by_vars.len().saturating_add(1);
        let map_grow = if next_map_cap > *bounds_cap {
            let new_t = hash_table_bytes(next_map_cap, size_of::<(Vec<usize>, (u128, u128))>());
            let old_t = hash_table_bytes(*bounds_cap, size_of::<(Vec<usize>, (u128, u128))>());
            *bounds_cap = next_map_cap.next_power_of_two().max(4);
            new_t.saturating_sub(old_t)
        } else {
            0
        };
        let need = key_bytes
            .saturating_add(order_grow)
            .saturating_add(map_grow);
        if need > 0 && !hooks.take(need) {
            return false;
        }
        let init = if is_min {
            (bound, u128::MAX)
        } else {
            (0, bound)
        };
        bounds_by_vars.insert(vars.clone(), init);
        var_order.push(vars);
        true
    };

    for (ci, c) in cons.iter().enumerate() {
        if ci.is_multiple_of(32) && hooks.poll(1) {
            drop(bounds_by_vars);
            drop(var_order);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
        if c.kind == CardKind::Max && c.n == 0 {
            continue;
        }
        let vars = matching_vars(c.role, &c.filler);
        match c.kind {
            CardKind::Min => {
                if c.n == 0 {
                    continue;
                }
                if vars.is_empty() {
                    drop(bounds_by_vars);
                    drop(var_order);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Unsat;
                }
                if !record_bound(
                    vars,
                    true,
                    u128::from(c.n),
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    hooks,
                ) {
                    drop(bounds_by_vars);
                    drop(var_order);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
            }
            CardKind::Max => {
                if vars.is_empty() {
                    continue;
                }
                if !record_bound(
                    vars,
                    false,
                    u128::from(c.n),
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    hooks,
                ) {
                    drop(bounds_by_vars);
                    drop(var_order);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
            }
        }
    }

    // Add forced self-neighbor constraint: one neighbor `x` simultaneously carrying all
    // active self-roles and satisfying `forced_self.filler`.
    if let Some(fs) = extra.forced_self {
        let mut req_role_mask = 0u64;
        for &r in &fs.roles {
            if let Some(&ri) = role_idx.get(&r) {
                req_role_mask |= 1u64 << ri;
            }
        }
        if req_role_mask != 0 {
            let mut vars = Vec::new();
            for (vi, &(rm, cm)) in regions.iter().enumerate() {
                if (rm & req_role_mask) == req_role_mask && fs.filler.eval(&atom_to_bit, cm) {
                    vars.push(vi);
                }
            }
            if vars.is_empty() {
                drop(bounds_by_vars);
                drop(var_order);
                hooks.release_to(entry_mark);
                return QcrOutcome::Unsat;
            }
            if !record_bound(
                vars,
                true,
                1,
                &mut bounds_by_vars,
                &mut var_order,
                &mut bounds_cap,
                hooks,
            ) {
                drop(bounds_by_vars);
                drop(var_order);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
        }
    }

    // Add Hall's subset lower bounds for cross-bucket cliques of provably distinct witnesses:
    // merge items with identical region sets `V_i == V_j` by summing weights, then partition into
    // connected components of the intersection graph `V_i ∩ V_j ≠ ∅`. Singleton components are
    // already enforced by their single bound, while overlapping components (`2 <= m <= 6`) emit
    // exact Hall subset bounds `sum(⋃_{i ∈ S} V_i) >= ∑ w_i`.
    for clq in extra.distinct_cliques {
        if !clq.iter().all(|(r, _, _)| role_idx.contains_key(r)) {
            continue;
        }
        if clq.len() < 2 {
            continue;
        }
        let mut merged: Vec<(Vec<usize>, u128)> = Vec::new();
        for (r, f, w) in clq {
            let mut vs = matching_vars(*r, f);
            vs.sort_unstable();
            vs.dedup();
            if vs.is_empty() {
                drop(merged);
                drop(bounds_by_vars);
                drop(var_order);
                hooks.release_to(entry_mark);
                return QcrOutcome::Unsat;
            }
            if let Some((_, existing_w)) = merged.iter_mut().find(|(evs, _)| *evs == vs) {
                *existing_w = existing_w.saturating_add(u128::from(*w));
            } else {
                merged.push((vs, u128::from(*w)));
            }
        }

        // Partition `merged` into connected components of the variable-set intersection graph.
        let m = merged.len();
        let mut seen_item = vec![false; m];
        let mut stack: Vec<usize> = Vec::new();
        let mut comp: Vec<usize> = Vec::new();
        for start in 0..m {
            if seen_item[start] {
                continue;
            }
            seen_item[start] = true;
            comp.clear();
            stack.clear();
            stack.push(start);
            while let Some(u) = stack.pop() {
                comp.push(u);
                for v in 0..m {
                    if !seen_item[v] {
                        let a = &merged[u].0;
                        let b = &merged[v].0;
                        let mut ia = 0usize;
                        let mut ib = 0usize;
                        let mut overlaps = false;
                        while ia < a.len() && ib < b.len() {
                            match a[ia].cmp(&b[ib]) {
                                std::cmp::Ordering::Equal => {
                                    overlaps = true;
                                    break;
                                }
                                std::cmp::Ordering::Less => ia += 1,
                                std::cmp::Ordering::Greater => ib += 1,
                            }
                        }
                        if overlaps {
                            seen_item[v] = true;
                            stack.push(v);
                        }
                    }
                }
            }
            if comp.len() == 1 {
                let (ref vs, w) = merged[comp[0]];
                if !record_bound(
                    vs.clone(),
                    true,
                    w,
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    hooks,
                ) {
                    drop(merged);
                    drop(bounds_by_vars);
                    drop(var_order);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                continue;
            }
            const MAX_HALL_CLIQUE: usize = 6;
            if comp.len() > MAX_HALL_CLIQUE {
                local_incomplete =
                    QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Budget));
                continue;
            }
            let k = comp.len();
            for mask in 1u32..(1u32 << k) {
                if hooks.poll(1) {
                    drop(merged);
                    drop(bounds_by_vars);
                    drop(var_order);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                let mut union_vars: Vec<usize> = Vec::new();
                let mut sum_w = 0u128;
                for (bit, &ci) in comp.iter().enumerate() {
                    if (mask >> bit) & 1 != 0 {
                        let (ref vs, w) = merged[ci];
                        union_vars.extend_from_slice(vs);
                        sum_w = sum_w.saturating_add(w);
                    }
                }
                union_vars.sort_unstable();
                union_vars.dedup();
                if union_vars.is_empty() {
                    drop(merged);
                    drop(bounds_by_vars);
                    drop(var_order);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Unsat;
                }
                if !record_bound(
                    union_vars,
                    true,
                    sum_w,
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    hooks,
                ) {
                    drop(merged);
                    drop(bounds_by_vars);
                    drop(var_order);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
            }
        }
    }

    // Add optional finite cardinality upper bounds on atoms (e.g. nominal sets).
    for &(atom, cap) in &bg.atom_caps {
        if let Some(&bit) = atom_to_bit.get(&atom) {
            let vars: Vec<usize> = regions
                .iter()
                .enumerate()
                .filter(|&(_, &(_, cm))| (cm >> bit) & 1 != 0)
                .map(|(vi, _)| vi)
                .collect();
            if !vars.is_empty()
                && !record_bound(
                    vars,
                    false,
                    u128::from(cap),
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    hooks,
                )
            {
                drop(bounds_by_vars);
                drop(var_order);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
        }
    }

    // Pre-compute and admit exact `lin_cons` storage BEFORE allocating it, then drop staging maps.
    let mut lin_cap = 0usize;
    let mut lin_term_bytes = 0usize;
    for vars in &var_order {
        let (lb, ub) = bounds_by_vars[vars];
        if lb > ub {
            drop(bounds_by_vars);
            drop(var_order);
            hooks.release_to(entry_mark);
            return QcrOutcome::Unsat;
        }
        let rows_for = if lb == ub {
            1
        } else {
            usize::from(lb > 0) + usize::from(ub < u128::MAX)
        };
        lin_cap = lin_cap.saturating_add(rows_for);
        lin_term_bytes = lin_term_bytes.saturating_add(
            rows_for
                .saturating_mul(vars.len())
                .saturating_mul(size_of::<(usize, i64)>()),
        );
    }
    let lin_bytes = lin_cap
        .saturating_mul(size_of::<LinConstraint>())
        .saturating_add(lin_term_bytes);
    if !hooks.take(lin_bytes) {
        drop(bounds_by_vars);
        drop(var_order);
        hooks.release_to(entry_mark);
        return QcrOutcome::Sat {
            entailed: Vec::new(),
            forced_overlap_disjs: Vec::new(),
            incomplete: Some(QcrIncomplete::Stopped),
        };
    }
    let mut lin_cons: Vec<LinConstraint> = Vec::with_capacity(lin_cap);
    for vars in var_order {
        let (lb, ub) = bounds_by_vars[&vars];
        if lb == ub {
            lin_cons.push(LinConstraint::unit_sum(&vars, Sense::Eq, lb));
        } else {
            if lb > 0 {
                lin_cons.push(LinConstraint::unit_sum(&vars, Sense::Ge, lb));
            }
            if ub < u128::MAX {
                lin_cons.push(LinConstraint::unit_sum(&vars, Sense::Le, ub));
            }
        }
    }
    drop(bounds_by_vars);
    // Keep only `lin_bytes` above `staging_mark` now that staging maps are dropped.
    hooks.release_to(staging_mark.saturating_add(lin_bytes));

    // 1. Check exact integer feasibility (clash detection).
    let sat_witness = match solve_ilp_tracked(nvars, &lin_cons, budget, hooks) {
        IlpStatus::Unsat => {
            drop(lin_cons);
            hooks.release_to(entry_mark);
            return QcrOutcome::Unsat;
        }
        IlpStatus::Sat(w) => {
            let w_bytes = w.capacity().saturating_mul(size_of::<u128>());
            if w_bytes > 0 && !hooks.take(w_bytes) {
                drop(w);
                drop(lin_cons);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
            w
        }
        IlpStatus::Budget => {
            drop(lin_cons);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Budget),
            };
        }
        IlpStatus::Stopped => {
            drop(lin_cons);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
    };

    // 1b. Soundness & forced-disjunction check for positive multi-atom overlaps (`>= 2` atoms):
    // Classify every multi-atom region into covered (mapped to its pre-interned overlap
    // existentials not yet in `already_active_ex`) vs uncovered. If the integer witness uses any
    // unchecked multi-atom region and no model avoids all of them, either emit a sound minimal
    // forced disjunction of covered overlap existentials or report `QcrIncomplete::Budget`.
    let mut forced_overlap_disjs: Vec<Vec<Ex>> = Vec::new();
    if extra.verify_overlaps
        && let Some(covered) = extra.covered_overlaps
    {
        let mut uncovered_vars: Vec<usize> = Vec::new();
        let mut covered_vars: Vec<usize> = Vec::new();
        let mut covered_by_ex: FxHashMap<Ex, Vec<usize>> = FxHashMap::default();
        let mut partial_by_ex: FxHashMap<Ex, Vec<usize>> = FxHashMap::default();
        let mut witness_uses_unchecked = false;

        let is_sorted_subset = |sub: &[u32], sup: &[u32]| -> bool {
            let mut j = 0usize;
            for &x in sub {
                while j < sup.len() && sup[j] < x {
                    j += 1;
                }
                if j >= sup.len() || sup[j] != x {
                    return false;
                }
                j += 1;
            }
            true
        };

        for (vi, &(rm, cm)) in regions.iter().enumerate() {
            if cm.count_ones() < 2 {
                continue;
            }
            let mut pos_atoms: Vec<u32> = Vec::new();
            for (bit, &a) in atoms.iter().enumerate() {
                if (cm >> bit) & 1 != 0 {
                    pos_atoms.push(a);
                }
            }
            let mut region_exes: Vec<Ex> = Vec::new();
            let mut all_roles_covered = true;
            for (ri, &r) in roles.iter().enumerate() {
                if (rm >> ri) & 1 == 0 {
                    continue;
                }
                if let Some(&(_, _, ex)) = covered
                    .iter()
                    .find(|(cr, subset, _)| *cr == r && subset == &pos_atoms)
                {
                    if !region_exes.contains(&ex) {
                        region_exes.push(ex);
                    }
                } else {
                    all_roles_covered = false;
                }
            }
            if !all_roles_covered {
                uncovered_vars.push(vi);
                if sat_witness[vi] > 0 {
                    witness_uses_unchecked = true;
                }
                // Record maximal covered multi-atom strict subsets (`subset ⊂ pos_atoms`) so
                // even an uncovered 4+-atom overlap still propagates any clashing covered subset.
                for (ri, &r) in roles.iter().enumerate() {
                    if (rm >> ri) & 1 == 0 {
                        continue;
                    }
                    let mut matching: Vec<(&[u32], Ex)> = covered
                        .iter()
                        .filter(|(cr, sub, _)| {
                            *cr == r
                                && sub.len() >= 2
                                && sub.len() < pos_atoms.len()
                                && is_sorted_subset(sub, &pos_atoms)
                        })
                        .map(|(_, sub, ex)| (sub.as_slice(), *ex))
                        .collect();
                    let max_len = matching.iter().map(|(s, _)| s.len()).max().unwrap_or(0);
                    matching.retain(|(s, _)| s.len() == max_len);
                    for (_, ex) in matching {
                        if extra.already_active_ex.is_none_or(|act| !act.contains(&ex)) {
                            let entry = partial_by_ex.entry(ex).or_default();
                            if !entry.contains(&vi) {
                                entry.push(vi);
                            }
                        }
                    }
                }
            } else {
                let pending: Vec<Ex> = region_exes
                    .into_iter()
                    .filter(|ex| extra.already_active_ex.is_none_or(|act| !act.contains(ex)))
                    .collect();
                if !pending.is_empty() {
                    covered_vars.push(vi);
                    for ex in pending {
                        covered_by_ex.entry(ex).or_default().push(vi);
                    }
                    if sat_witness[vi] > 0 {
                        witness_uses_unchecked = true;
                    }
                }
            }
        }

        if witness_uses_unchecked {
            let test_zero_vars = |zero_vars: &[usize], hooks: &mut HookTracker<'_>| -> IlpStatus {
                if zero_vars.is_empty() {
                    return IlpStatus::Sat(Vec::new());
                }
                let mark = hooks.held();
                let check_bytes = lin_cons_bytes(&lin_cons)
                    .saturating_add(size_of::<LinConstraint>())
                    .saturating_add(zero_vars.len().saturating_mul(size_of::<(usize, i64)>()));
                if !hooks.take(check_bytes) {
                    return IlpStatus::Stopped;
                }
                let mut check = Vec::with_capacity(lin_cons.len() + 1);
                check.extend(lin_cons.iter().cloned());
                check.push(LinConstraint::unit_sum(zero_vars, Sense::Eq, 0));
                let res = solve_ilp_tracked(nvars, &check, budget, hooks);
                drop(check);
                hooks.release_to(mark);
                res
            };

            let mut all_unchecked = Vec::with_capacity(covered_vars.len() + uncovered_vars.len());
            all_unchecked.extend_from_slice(&covered_vars);
            all_unchecked.extend_from_slice(&uncovered_vars);
            all_unchecked.sort_unstable();
            all_unchecked.dedup();

            match test_zero_vars(&all_unchecked, hooks) {
                IlpStatus::Sat(_) => {
                    // A feasible integer model avoids every unchecked multi-atom overlap.
                }
                IlpStatus::Stopped => {
                    drop(sat_witness);
                    drop(lin_cons);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                IlpStatus::Budget => {
                    local_incomplete =
                        QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Budget));
                }
                IlpStatus::Unsat => {
                    // Every feasible integer solution uses at least one unchecked multi-atom region.
                    let mut must_emit_covered = false;
                    let mut uncovered_unavoidable = false;
                    if uncovered_vars.is_empty() {
                        must_emit_covered = true;
                    } else {
                        // First check whether uncovered overlaps themselves are unavoidable.
                        match test_zero_vars(&uncovered_vars, hooks) {
                            IlpStatus::Stopped => {
                                drop(sat_witness);
                                drop(lin_cons);
                                hooks.release_to(entry_mark);
                                return QcrOutcome::Sat {
                                    entailed: Vec::new(),
                                    forced_overlap_disjs: Vec::new(),
                                    incomplete: Some(QcrIncomplete::Stopped),
                                };
                            }
                            IlpStatus::Unsat => {
                                uncovered_unavoidable = true;
                                local_incomplete = QcrIncomplete::merge(
                                    local_incomplete,
                                    Some(QcrIncomplete::Budget),
                                );
                            }
                            IlpStatus::Budget => {
                                local_incomplete = QcrIncomplete::merge(
                                    local_incomplete,
                                    Some(QcrIncomplete::Budget),
                                );
                            }
                            IlpStatus::Sat(_) => {
                                // Check whether covered overlaps are STILL required even with
                                // uncovered overlaps allowed.
                                match test_zero_vars(&covered_vars, hooks) {
                                    IlpStatus::Stopped => {
                                        drop(sat_witness);
                                        drop(lin_cons);
                                        hooks.release_to(entry_mark);
                                        return QcrOutcome::Sat {
                                            entailed: Vec::new(),
                                            forced_overlap_disjs: Vec::new(),
                                            incomplete: Some(QcrIncomplete::Stopped),
                                        };
                                    }
                                    IlpStatus::Unsat => {
                                        must_emit_covered = true;
                                    }
                                    IlpStatus::Sat(_) | IlpStatus::Budget => {
                                        local_incomplete = QcrIncomplete::merge(
                                            local_incomplete,
                                            Some(QcrIncomplete::Budget),
                                        );
                                    }
                                }
                            }
                        }
                    }

                    if uncovered_unavoidable && !partial_by_ex.is_empty() {
                        // Propagate sound forced maximal covered subsets of the unavoidable
                        // uncovered regions so any clashing pair/triple refutes the branch.
                        let mut pgroups: Vec<(Ex, Vec<usize>)> =
                            partial_by_ex.into_iter().collect();
                        pgroups.sort_unstable_by_key(|&(ex, _)| ex);
                        const MAX_PARTIAL_CHECK: usize = 16;
                        if pgroups.len() <= MAX_PARTIAL_CHECK {
                            let mut any_unit = false;
                            for (ex, vs) in &pgroups {
                                // Include covered regions that also satisfy `ex`, if any.
                                let mut all_for_ex = vs.clone();
                                if let Some(cov_vs) = covered_by_ex.get(ex) {
                                    all_for_ex.extend_from_slice(cov_vs);
                                    all_for_ex.sort_unstable();
                                    all_for_ex.dedup();
                                }
                                match test_zero_vars(&all_for_ex, hooks) {
                                    IlpStatus::Unsat => {
                                        forced_overlap_disjs.push(vec![*ex]);
                                        any_unit = true;
                                    }
                                    IlpStatus::Stopped => {
                                        drop(sat_witness);
                                        drop(lin_cons);
                                        hooks.release_to(entry_mark);
                                        return QcrOutcome::Sat {
                                            entailed: Vec::new(),
                                            forced_overlap_disjs: Vec::new(),
                                            incomplete: Some(QcrIncomplete::Stopped),
                                        };
                                    }
                                    IlpStatus::Sat(_) | IlpStatus::Budget => {}
                                }
                            }
                            if !any_unit {
                                let mut all_pvars: Vec<usize> = Vec::new();
                                for (ex, vs) in &pgroups {
                                    all_pvars.extend_from_slice(vs);
                                    if let Some(cov_vs) = covered_by_ex.get(ex) {
                                        all_pvars.extend_from_slice(cov_vs);
                                    }
                                }
                                all_pvars.sort_unstable();
                                all_pvars.dedup();
                                if matches!(test_zero_vars(&all_pvars, hooks), IlpStatus::Unsat) {
                                    let disj: Vec<Ex> =
                                        pgroups.into_iter().map(|(ex, _)| ex).collect();
                                    if !disj.is_empty() {
                                        forced_overlap_disjs.push(disj);
                                    }
                                }
                            }
                        }
                    }

                    if must_emit_covered && !covered_by_ex.is_empty() {
                        let mut groups: Vec<(Ex, Vec<usize>)> = covered_by_ex.into_iter().collect();
                        groups.sort_unstable_by_key(|&(ex, _)| ex);
                        const MAX_OVERLAP_DISJ: usize = 16;
                        if groups.len() > MAX_OVERLAP_DISJ {
                            local_incomplete =
                                QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Budget));
                        } else {
                            // Shrink `groups` by greedy deletion so unreachable satisfiable
                            // overlaps never weaken the forced disjunction.
                            let mut idx = 0;
                            let mut stopped = false;
                            while idx < groups.len() && groups.len() > 1 {
                                let mut rem_vars: Vec<usize> = Vec::new();
                                for (j, (_, vs)) in groups.iter().enumerate() {
                                    if j != idx {
                                        rem_vars.extend_from_slice(vs);
                                    }
                                }
                                rem_vars.sort_unstable();
                                rem_vars.dedup();
                                match test_zero_vars(&rem_vars, hooks) {
                                    IlpStatus::Unsat => {
                                        groups.remove(idx);
                                    }
                                    IlpStatus::Stopped => {
                                        stopped = true;
                                        break;
                                    }
                                    IlpStatus::Sat(_) | IlpStatus::Budget => {
                                        idx += 1;
                                    }
                                }
                            }
                            if stopped {
                                drop(sat_witness);
                                drop(lin_cons);
                                hooks.release_to(entry_mark);
                                return QcrOutcome::Sat {
                                    entailed: Vec::new(),
                                    forced_overlap_disjs: Vec::new(),
                                    incomplete: Some(QcrIncomplete::Stopped),
                                };
                            }
                            let disj: Vec<Ex> = groups.into_iter().map(|(ex, _)| ex).collect();
                            if !disj.is_empty() {
                                forced_overlap_disjs.push(disj);
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. If there are no queries to evaluate, we are done!
    if queries.is_empty() {
        drop(sat_witness);
        drop(lin_cons);
        hooks.release_to(entry_mark);
        return QcrOutcome::Sat {
            entailed: Vec::new(),
            forced_overlap_disjs,
            incomplete: local_incomplete,
        };
    }

    // Build a single Phase I simplex tableau once and reuse it for all LP min/max queries.
    let tab_mark = hooks.held();
    let tab = match SimplexTableau::phase_one(nvars, &lin_cons, budget.max_pivots, hooks) {
        Ok(t) => t,
        Err(LpStatus::Infeasible) => {
            drop(sat_witness);
            drop(lin_cons);
            hooks.release_to(entry_mark);
            return QcrOutcome::Unsat;
        }
        Err(LpStatus::Stopped) => {
            drop(sat_witness);
            drop(lin_cons);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs,
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
        Err(LpStatus::Budget | LpStatus::Optimal(_) | LpStatus::Unbounded) => {
            drop(sat_witness);
            drop(lin_cons);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs,
                incomplete: Some(QcrIncomplete::Budget),
            };
        }
    };

    let mut entailed = Vec::new();
    // Memoize `(is_at_least, vars, target) -> QueryProof` across queries in this component,
    // admitting every cached key and table growth through `hooks`.
    let mut proof_cache: FxHashMap<(bool, Vec<usize>, u128), QueryProof> = FxHashMap::default();
    let mut proof_cache_cap = 0usize;
    let insert_proof = |cache: &mut FxHashMap<(bool, Vec<usize>, u128), QueryProof>,
                        cap: &mut usize,
                        key: (bool, Vec<usize>, u128),
                        val: QueryProof,
                        hooks: &mut HookTracker<'_>|
     -> bool {
        let key_bytes = key.1.capacity().saturating_mul(size_of::<usize>());
        let next_len = cache.len().saturating_add(1);
        let table_grow = if next_len > *cap {
            let new_t = hash_table_bytes(
                next_len,
                size_of::<((bool, Vec<usize>, u128), QueryProof)>(),
            );
            let old_t = hash_table_bytes(*cap, size_of::<((bool, Vec<usize>, u128), QueryProof)>());
            *cap = next_len.next_power_of_two().max(4);
            new_t.saturating_sub(old_t)
        } else {
            0
        };
        if !hooks.take(key_bytes.saturating_add(table_grow)) {
            return false;
        }
        cache.insert(key, val);
        true
    };

    for &(qi, q) in queries {
        if hooks.poll(1) {
            local_incomplete = QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Stopped));
            break;
        }
        let vars = matching_vars(q.role(), q.filler());
        let proof = match *q {
            CardQuery::AtLeast { n: 0, .. } => QueryProof::Entailed,
            CardQuery::AtLeast { n, .. } => {
                let target = u128::from(n);
                let key = (true, vars.clone(), target);
                if let Some(&cached) = proof_cache.get(&key) {
                    cached
                } else {
                    let p = prove_at_least(
                        nvars,
                        &lin_cons,
                        &sat_witness,
                        &tab,
                        &vars,
                        target,
                        budget,
                        hooks,
                    );
                    if !insert_proof(&mut proof_cache, &mut proof_cache_cap, key, p, hooks) {
                        QueryProof::Incomplete(QcrIncomplete::Stopped)
                    } else {
                        p
                    }
                }
            }
            CardQuery::AtMost { n, .. } => {
                let target = u128::from(n);
                let key = (false, vars.clone(), target);
                if let Some(&cached) = proof_cache.get(&key) {
                    cached
                } else {
                    let p = prove_at_most(
                        nvars,
                        &lin_cons,
                        &sat_witness,
                        &tab,
                        &vars,
                        target,
                        budget,
                        hooks,
                    );
                    if !insert_proof(&mut proof_cache, &mut proof_cache_cap, key, p, hooks) {
                        QueryProof::Incomplete(QcrIncomplete::Stopped)
                    } else {
                        p
                    }
                }
            }
            CardQuery::Exact { n, .. } => {
                let target = u128::from(n);
                let lb_key = (true, vars.clone(), target);
                let lb_proof = if let Some(&cached) = proof_cache.get(&lb_key) {
                    cached
                } else {
                    let p = prove_at_least(
                        nvars,
                        &lin_cons,
                        &sat_witness,
                        &tab,
                        &vars,
                        target,
                        budget,
                        hooks,
                    );
                    if !insert_proof(&mut proof_cache, &mut proof_cache_cap, lb_key, p, hooks) {
                        QueryProof::Incomplete(QcrIncomplete::Stopped)
                    } else {
                        p
                    }
                };
                match lb_proof {
                    QueryProof::NotEntailed => QueryProof::NotEntailed,
                    QueryProof::Incomplete(QcrIncomplete::Stopped) => {
                        QueryProof::Incomplete(QcrIncomplete::Stopped)
                    }
                    QueryProof::Entailed | QueryProof::Incomplete(QcrIncomplete::Budget) => {
                        let ub_key = (false, vars.clone(), target);
                        let ub_proof = if let Some(&cached) = proof_cache.get(&ub_key) {
                            cached
                        } else {
                            let p = prove_at_most(
                                nvars,
                                &lin_cons,
                                &sat_witness,
                                &tab,
                                &vars,
                                target,
                                budget,
                                hooks,
                            );
                            if !insert_proof(
                                &mut proof_cache,
                                &mut proof_cache_cap,
                                ub_key,
                                p,
                                hooks,
                            ) {
                                QueryProof::Incomplete(QcrIncomplete::Stopped)
                            } else {
                                p
                            }
                        };
                        match (lb_proof, ub_proof) {
                            (_, QueryProof::NotEntailed) => QueryProof::NotEntailed,
                            (QueryProof::Entailed, QueryProof::Entailed) => QueryProof::Entailed,
                            (_, QueryProof::Incomplete(QcrIncomplete::Stopped)) => {
                                QueryProof::Incomplete(QcrIncomplete::Stopped)
                            }
                            _ => QueryProof::Incomplete(QcrIncomplete::Budget),
                        }
                    }
                }
            }
        };
        match proof {
            QueryProof::Entailed => entailed.push(qi),
            QueryProof::NotEntailed => {}
            QueryProof::Incomplete(reason) => {
                local_incomplete = QcrIncomplete::merge(local_incomplete, Some(reason));
                if reason == QcrIncomplete::Stopped {
                    break;
                }
            }
        }
    }

    drop(proof_cache);
    drop(tab);
    hooks.release_to(tab_mark);
    drop(sat_witness);
    drop(lin_cons);
    hooks.release_to(entry_mark);
    QcrOutcome::Sat {
        entailed,
        forced_overlap_disjs,
        incomplete: local_incomplete,
    }
}

/// Depth-first enumeration of valid concept truth masks over `0..na`, pruning branches
/// as soon as any subsumption, disjointness, or propositional clause is violated.
fn enumerate_concept_masks(
    na: usize,
    subs: &[(u32, u32)],
    disj: &[u64],
    clauses: &[(u64, u64)],
    max_masks: usize,
    hooks: &mut HookTracker<'_>,
    out: &mut Vec<u64>,
) -> EnumMasksResult {
    // Stack frames: `(bit_index, assigned_mask, true_mask)`.
    let stack_cap = na.saturating_mul(2).saturating_add(2);
    let mark = hooks.held();
    if !hooks.take(stack_cap.saturating_mul(size_of::<(usize, u64, u64)>())) {
        return EnumMasksResult::Stopped;
    }
    let mut stack: Vec<(usize, u64, u64)> = Vec::with_capacity(stack_cap);
    stack.push((0, 0, 0));
    let mut steps = 0usize;

    while let Some((idx, assigned, trues)) = stack.pop() {
        steps += 1;
        if steps.is_multiple_of(64) && hooks.poll(1) {
            drop(stack);
            hooks.release_to(mark);
            return EnumMasksResult::Stopped;
        }
        // Check partial assignment against all constraints.
        let falses = assigned & !trues;
        let sub_viol = subs
            .iter()
            .any(|&(a, b)| ((trues >> a) & 1 != 0) && ((falses >> b) & 1 != 0));
        if sub_viol {
            continue;
        }
        let disj_viol = disj.iter().any(|&d| (trues & d).count_ones() >= 2);
        if disj_viol {
            continue;
        }
        let clause_viol = clauses
            .iter()
            .any(|&(b, h)| (trues & b) == b && (falses & h) == h);
        if clause_viol {
            continue;
        }

        if idx == na {
            if out.len() == out.capacity() {
                let grow = out
                    .capacity()
                    .saturating_mul(2)
                    .max(4)
                    .saturating_mul(size_of::<u64>());
                if !hooks.take(grow) {
                    drop(stack);
                    hooks.release_to(mark);
                    return EnumMasksResult::Stopped;
                }
            }
            out.push(trues);
            if out.len() > max_masks {
                drop(stack);
                hooks.release_to(mark);
                return EnumMasksResult::Budget;
            }
            continue;
        }

        let bit = 1u64 << idx;
        // Push false branch then true branch.
        stack.push((idx + 1, assigned | bit, trues));
        stack.push((idx + 1, assigned | bit, trues | bit));
    }
    drop(stack);
    hooks.release(stack_cap.saturating_mul(size_of::<(usize, u64, u64)>()));
    EnumMasksResult::Ok
}

// ============================================================================
// Tier D Normalization & Saturation Algebraic Index Metadata
// ============================================================================

/// A positive algebraic cardinality premise recorded for a holder expression `holder`:
/// whenever `holder` holds at a context, `role`, `filler`, `kind`, and `n` constrain
/// the context's role fillers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CardPremise {
    pub(crate) holder: Ex,
    pub(crate) role: Role,
    pub(crate) filler: FillerExpr,
    pub(crate) kind: CardKind,
    pub(crate) n: u64,
}

/// A negative or derived algebraic cardinality target recorded during normalization:
/// whenever the optional `guard` holds and `query` is entailed by the context's active
/// cardinality premises, the target `head` holds as a disjunction (or unit when `head.len() == 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CardTarget {
    pub(crate) guard: Option<Ex>,
    pub(crate) query: CardQuery,
    pub(crate) head: Vec<Ex>,
}

/// Algebraic cardinality data produced during `dl_norm::normalize` and carried on `DlAx`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CardAx {
    pub(crate) premises: Vec<CardPremise>,
    pub(crate) targets: Vec<CardTarget>,
    /// Normalized universal holders `(forall_ex, role, forbidden_filler)` encoding
    /// `≤ 0 role.forbidden_filler` (including Boolean union/conjunction/complement fillers
    /// of `ObjectAllValuesFrom` and `ObjectMaxCardinality(0)`).
    pub(crate) universals: Vec<(Ex, Role, FillerExpr)>,
    /// Compound role range expressions `(role, range_filler)` from `ObjectPropertyRange`.
    pub(crate) ranges: Vec<(Role, FillerExpr)>,
    /// Mapping from local concept atom IDs back to interned `Ex` IDs (for named classes,
    /// nominals, and interned expressions whose TBox constraints can be projected).
    pub(crate) atom_to_ex: Vec<Option<Ex>>,
    /// Atom IDs that represent singleton nominals `{o}` (finite capacity 1).
    pub(crate) nominal_atoms: Vec<u32>,
    /// Pre-interned filler-subset existentials `(role, sorted_atoms, exist_ex)` (singletons,
    /// pairs, triples, and TBox conjunctions) so that when LP proves `min(role.⋀atoms) >= 1`,
    /// saturation emits `exist_ex` to verify satisfiability of the forced overlap.
    pub(crate) subset_exists: Vec<(Role, Vec<u32>, Ex)>,
}

impl CardAx {
    pub(crate) fn is_empty(&self) -> bool {
        self.premises.is_empty() && self.targets.is_empty()
    }

    pub(crate) fn bytes_poll<E>(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<usize, E> {
        let mut total = self
            .premises
            .capacity()
            .saturating_mul(size_of::<CardPremise>())
            .saturating_add(
                self.targets
                    .capacity()
                    .saturating_mul(size_of::<CardTarget>()),
            )
            .saturating_add(self.universals.capacity().saturating_mul(size_of::<(
                Ex,
                Role,
                FillerExpr,
            )>()))
            .saturating_add(
                self.ranges
                    .capacity()
                    .saturating_mul(size_of::<(Role, FillerExpr)>()),
            )
            .saturating_add(
                self.atom_to_ex
                    .capacity()
                    .saturating_mul(size_of::<Option<Ex>>()),
            )
            .saturating_add(
                self.nominal_atoms
                    .capacity()
                    .saturating_mul(size_of::<u32>()),
            )
            .saturating_add(self.subset_exists.capacity().saturating_mul(size_of::<(
                Role,
                Vec<u32>,
                Ex,
            )>()));
        for p in &self.premises {
            tick(1)?;
            total = total.saturating_add(p.filler.bytes());
        }
        for t in &self.targets {
            tick(1)?;
            total = total
                .saturating_add(t.query.filler().bytes())
                .saturating_add(t.head.capacity().saturating_mul(size_of::<Ex>()));
        }
        for (_, _, expr) in &self.universals {
            tick(1)?;
            total = total.saturating_add(expr.bytes());
        }
        for (_, expr) in &self.ranges {
            tick(1)?;
            total = total.saturating_add(expr.bytes());
        }
        for (_, atoms, _) in &self.subset_exists {
            tick(1)?;
            total = total.saturating_add(atoms.capacity().saturating_mul(size_of::<u32>()));
        }
        Ok(total)
    }

    pub(crate) fn logical_bytes(&self) -> usize {
        self.premises
            .iter()
            .map(|p| size_of::<CardPremise>() + p.filler.bytes())
            .sum::<usize>()
            + self
                .targets
                .iter()
                .map(|t| {
                    size_of::<CardTarget>()
                        + t.query.filler().bytes()
                        + t.head.len() * size_of::<Ex>()
                })
                .sum::<usize>()
            + self
                .universals
                .iter()
                .map(|(_, _, e)| size_of::<(Ex, Role, FillerExpr)>() + e.bytes())
                .sum::<usize>()
            + self
                .ranges
                .iter()
                .map(|(_, e)| size_of::<(Role, FillerExpr)>() + e.bytes())
                .sum::<usize>()
            + self.atom_to_ex.len() * size_of::<Option<Ex>>()
            + self.nominal_atoms.len() * size_of::<u32>()
            + self
                .subset_exists
                .iter()
                .map(|(_, a, _)| size_of::<(Role, Vec<u32>, Ex)>() + a.len() * size_of::<u32>())
                .sum::<usize>()
    }
}

/// Immutable indexed algebraic cardinality engine attached to `DlIx`.
#[derive(Default)]
pub(crate) struct CardIx {
    pub(crate) premises: Vec<CardPremise>,
    pub(crate) by_holder: FxHashMap<Ex, Vec<u32>>,
    /// Holders carrying at least one compact minimum (`kind == Min && n > MAX_MIN`).
    pub(crate) compact_min_holders: FxHashSet<Ex>,
    pub(crate) targets: Vec<CardTarget>,
    pub(crate) targets_by_role: FxHashMap<Role, Vec<u32>>,
    pub(crate) target_guards: FxHashSet<Ex>,
    /// Universal holders `(forall_ex -> (role, forbidden_filler))` representing `≤0 role.forbidden`.
    pub(crate) universals: FxHashMap<Ex, (Role, FillerExpr)>,
    pub(crate) subset_exists: Vec<(Role, Vec<u32>, Ex)>,
    pub(crate) ex_to_atom: FxHashMap<Ex, u32>,
    /// Projected filler constraints for ordinary existential fillers `f` not in `ex_to_atom`.
    pub(crate) exist_filler: FxHashMap<Ex, FillerExpr>,
    /// Tracked atoms known disjoint from an `Ex` (for self-neighbors and rooted constants).
    pub(crate) disjoint_with_atom: FxHashMap<Ex, Vec<u32>>,
    /// Disjoint-set memberships `(set_id, member_slot)` reachable from each `Ex` via told
    /// subsumptions and conjunction projections, preserving proven pairwise distinctness
    /// between untracked existential fillers and `DifferentIndividuals` nominals.
    pub(crate) filler_disj_tags: FxHashMap<Ex, Vec<(u32, u32)>>,
    pub(crate) bg: QcrBackground,
    /// Set of roles participating in premises/targets, closed BOTH upward (superroles)
    /// and downward (subroles).
    pub(crate) tracked_roles: FxHashSet<Role>,
}

impl CardIx {
    pub(crate) fn is_empty(&self) -> bool {
        self.premises.is_empty()
    }

    /// Returns `true` when `a` and `b` are provably disjoint classes or distinct individuals
    /// in the indexed TBox/ABox background (including `DifferentIndividuals` and disjoint
    /// untracked existential fillers).
    pub(crate) fn fillers_disjoint(&self, a: Ex, b: Ex) -> bool {
        if a == b {
            return false;
        }
        if let (Some(ta), Some(tb)) = (self.filler_disj_tags.get(&a), self.filler_disj_tags.get(&b))
        {
            for &(sa, slota) in ta {
                for &(sb, slotb) in tb {
                    if sa == sb && slota != slotb {
                        return true;
                    }
                }
            }
        }
        if let Some(&aid) = self.ex_to_atom.get(&a)
            && self
                .disjoint_with_atom
                .get(&b)
                .is_some_and(|v| v.binary_search(&aid).is_ok())
        {
            return true;
        }
        if let Some(&bid) = self.ex_to_atom.get(&b)
            && self
                .disjoint_with_atom
                .get(&a)
                .is_some_and(|v| v.binary_search(&bid).is_ok())
        {
            return true;
        }
        false
    }

    /// Builds `CardIx` from normalized `CardAx` plus closed role hierarchy, disjointness,
    /// ranges, and TBox subsumption/disjointness/clause background, polling `tick` and
    /// admitting transient and retained allocations BEFORE they grow through `admit`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_admitted<E>(
        card: &CardAx,
        role_supers: &[Vec<Role>],
        role_disjoint: &[(Role, Role)],
        role_ranges: &[Option<Ex>],
        told_subs: &[(Ex, Ex)],
        disjoint_sets: &[Vec<Ex>],
        dl_clauses: &[(Vec<Ex>, Vec<Ex>)],
        conj_operands: &[(Ex, Ex, Ex)],
        exist_nodes: &[(Role, Ex)],
        nominal_exes: &FxHashSet<Ex>,
        max_min: u64,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
        admit: &mut impl FnMut(usize, bool) -> Result<(), E>,
    ) -> Result<(Self, usize), E> {
        if card.premises.is_empty() {
            return Ok((Self::default(), 0));
        }
        tick(1)?;

        let mut scratch_live = 0usize;
        let mut take_scratch =
            |bytes: usize, admit: &mut dyn FnMut(usize, bool) -> Result<(), E>| -> Result<(), E> {
                if bytes > 0 {
                    admit(bytes, true)?;
                    scratch_live = scratch_live.saturating_add(bytes);
                }
                Ok(())
            };

        // Pre-admit initial premise/target/atom lookup maps BEFORE allocating any of them.
        let init_est = hash_table_bytes(card.premises.len(), size_of::<(Ex, Vec<u32>)>())
            .saturating_add(card.premises.len().saturating_mul(size_of::<u32>() * 4))
            .saturating_add(hash_table_bytes(card.premises.len(), size_of::<Ex>()))
            .saturating_add(hash_table_bytes(
                card.premises.len().saturating_add(card.targets.len()),
                size_of::<Role>(),
            ))
            .saturating_add(hash_table_bytes(
                card.targets.len(),
                size_of::<(Role, Vec<u32>)>(),
            ))
            .saturating_add(card.targets.len().saturating_mul(size_of::<u32>() * 4))
            .saturating_add(hash_table_bytes(card.targets.len(), size_of::<Ex>()))
            .saturating_add(hash_table_bytes(
                card.atom_to_ex.len(),
                size_of::<(Ex, u32)>(),
            ));
        take_scratch(init_est, admit)?;

        let mut by_holder: FxHashMap<Ex, Vec<u32>> =
            FxHashMap::with_capacity_and_hasher(card.premises.len(), Default::default());
        let mut compact_min_holders: FxHashSet<Ex> =
            FxHashSet::with_capacity_and_hasher(card.premises.len(), Default::default());
        let mut tracked_roles: FxHashSet<Role> = FxHashSet::with_capacity_and_hasher(
            card.premises.len().saturating_add(card.targets.len()),
            Default::default(),
        );
        for (i, p) in card.premises.iter().enumerate() {
            tick(1)?;
            by_holder.entry(p.holder).or_default().push(i as u32);
            if p.kind == CardKind::Min && p.n > max_min {
                compact_min_holders.insert(p.holder);
            }
            tracked_roles.insert(p.role);
        }
        let mut targets_by_role: FxHashMap<Role, Vec<u32>> =
            FxHashMap::with_capacity_and_hasher(card.targets.len(), Default::default());
        let mut target_guards: FxHashSet<Ex> =
            FxHashSet::with_capacity_and_hasher(card.targets.len(), Default::default());
        for (i, t) in card.targets.iter().enumerate() {
            tick(1)?;
            targets_by_role
                .entry(t.query.role())
                .or_default()
                .push(i as u32);
            tracked_roles.insert(t.query.role());
            if let Some(g) = t.guard {
                target_guards.insert(g);
            }
        }

        let mut ex_to_atom: FxHashMap<Ex, u32> =
            FxHashMap::with_capacity_and_hasher(card.atom_to_ex.len(), Default::default());
        for (aid, maybe_ex) in card.atom_to_ex.iter().enumerate() {
            tick(1)?;
            if let Some(ex) = maybe_ex {
                ex_to_atom.insert(*ex, aid as u32);
            }
        }

        // Expand tracked roles BOTH upward (superroles) AND downward (subroles), admitting
        // role-closure storage BEFORE allocating/cloning superrole vectors.
        let mut sub_count = 0usize;
        for sups in role_supers {
            tick(1)?;
            if sups.iter().any(|s| tracked_roles.contains(s)) {
                sub_count = sub_count.saturating_add(1);
            }
        }
        let sub_est = sub_count
            .saturating_mul(size_of::<Role>())
            .saturating_add(hash_table_bytes(
                tracked_roles.len().saturating_add(sub_count),
                size_of::<Role>(),
            ));
        take_scratch(sub_est, admit)?;

        let mut sub_roles: Vec<Role> = Vec::with_capacity(sub_count);
        for (r_idx, sups) in role_supers.iter().enumerate() {
            tick(1)?;
            if sups.iter().any(|s| tracked_roles.contains(s)) {
                sub_roles.push(r_idx as Role);
            }
        }
        tracked_roles.reserve(sub_roles.len());
        for r in sub_roles {
            tracked_roles.insert(r);
        }

        // Admit `seed_roles`, superrole expansion, and `role_supers_map` before cloning.
        let mut supers_vec_bytes = 0usize;
        let mut max_expanded_roles = tracked_roles.len();
        for &r in &tracked_roles {
            tick(1)?;
            let slen = role_supers
                .get(r as usize)
                .map_or(1, |s| s.len().saturating_add(1));
            supers_vec_bytes =
                supers_vec_bytes.saturating_add(slen.saturating_mul(size_of::<Role>()));
            max_expanded_roles = max_expanded_roles.saturating_add(slen);
        }
        let role_map_cap = max_expanded_roles.min(role_supers.len().max(tracked_roles.len()));
        let role_map_est = tracked_roles
            .len()
            .saturating_mul(size_of::<Role>())
            .saturating_add(hash_table_bytes(
                role_map_cap,
                size_of::<(Role, Vec<Role>)>(),
            ))
            .saturating_add(hash_table_bytes(role_map_cap, size_of::<Role>()))
            .saturating_add(supers_vec_bytes);
        take_scratch(role_map_est, admit)?;

        let mut role_supers_map: FxHashMap<Role, Vec<Role>> =
            FxHashMap::with_capacity_and_hasher(role_map_cap, Default::default());
        tracked_roles.reserve(role_map_cap.saturating_sub(tracked_roles.len()));
        let seed_roles: Vec<Role> = tracked_roles.iter().copied().collect();
        for r in seed_roles {
            tick(1)?;
            let mut sups = role_supers
                .get(r as usize)
                .cloned()
                .unwrap_or_else(|| vec![r]);
            if sups.binary_search(&r).is_err() {
                sups.push(r);
                sups.sort_unstable();
            }
            for &s in &sups {
                tracked_roles.insert(s);
            }
            role_supers_map.insert(r, sups);
        }
        let all_tracked_est = tracked_roles.len().saturating_mul(size_of::<Role>());
        take_scratch(all_tracked_est, admit)?;
        let all_tracked: Vec<Role> = tracked_roles.iter().copied().collect();
        for r in all_tracked {
            tick(1)?;
            if let std::collections::hash_map::Entry::Vacant(e) = role_supers_map.entry(r) {
                let slen = role_supers
                    .get(r as usize)
                    .map_or(1, |s| s.len().saturating_add(1));
                take_scratch(slen.saturating_mul(size_of::<Role>()), admit)?;
                let mut sups = role_supers
                    .get(r as usize)
                    .cloned()
                    .unwrap_or_else(|| vec![r]);
                if sups.binary_search(&r).is_err() {
                    sups.push(r);
                    sups.sort_unstable();
                }
                e.insert(sups);
            }
        }

        // Collect disjoint role pairs and propagate inherited superrole disjointness down
        // to every pair `(u, v)` of tracked roles (including `u == v` for self-disjoint roles),
        // admitting buffer growth BEFORE pushing so quadratic role-pair blowups refuse cleanly.
        let base_count = role_disjoint
            .iter()
            .filter(|(a, b)| tracked_roles.contains(a) && tracked_roles.contains(b))
            .count();
        take_scratch(
            base_count
                .saturating_mul(size_of::<(Role, Role)>())
                .saturating_mul(2),
            admit,
        )?;
        let mut base_rdis: Vec<(Role, Role)> = Vec::with_capacity(base_count);
        for &(a, b) in role_disjoint {
            if tracked_roles.contains(&a) && tracked_roles.contains(&b) {
                base_rdis.push((a, b));
            }
        }
        let mut rdis: Vec<(Role, Role)> = Vec::with_capacity(base_count);
        rdis.extend_from_slice(&base_rdis);
        if !base_rdis.is_empty() {
            take_scratch(tracked_roles.len().saturating_mul(size_of::<Role>()), admit)?;
            let tracked_vec: Vec<Role> = tracked_roles.iter().copied().collect();
            for &u in &tracked_vec {
                let su = &role_supers_map[&u];
                for &v in &tracked_vec {
                    tick(1)?;
                    let sv = &role_supers_map[&v];
                    let inherits = base_rdis.iter().any(|&(p, q)| {
                        (su.binary_search(&p).is_ok() && sv.binary_search(&q).is_ok())
                            || (su.binary_search(&q).is_ok() && sv.binary_search(&p).is_ok())
                    });
                    if inherits {
                        if rdis.len() == rdis.capacity() {
                            let next_cap = rdis.capacity().saturating_mul(2).max(16);
                            let grow = next_cap.saturating_mul(size_of::<(Role, Role)>());
                            take_scratch(grow, admit)?;
                        }
                        rdis.push((u, v));
                    }
                }
            }
            rdis.sort_unstable();
            rdis.dedup();
        }
        drop(base_rdis);

        // Build adjacency of told subsumptions and conjunction projections (forward and reverse).
        let adj_est = hash_table_bytes(
            told_subs.len().saturating_add(conj_operands.len()),
            size_of::<(Ex, Vec<Ex>)>(),
        );
        take_scratch(adj_est, admit)?;
        let mut adj: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
        let mut rev_adj: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
        for &(a, b) in told_subs {
            tick(1)?;
            adj.entry(a).or_default().push(b);
            rev_adj.entry(b).or_default().push(a);
        }
        for &(c, a, b) in conj_operands {
            tick(1)?;
            let entry = adj.entry(c).or_default();
            entry.push(a);
            entry.push(b);
            rev_adj.entry(a).or_default().push(c);
            rev_adj.entry(b).or_default().push(c);
        }

        let top_ex = super::index::TOP;
        let bottom_ex = super::index::BOTTOM;

        // Gather all propositional TBox clauses over `Ex` for sound Davis-Putnam projection
        // onto tracked atoms, role range markers, and ordinary existential filler markers.
        let mut max_ex: u32 = bottom_ex.max(top_ex);
        for &ex in ex_to_atom.keys() {
            max_ex = max_ex.max(ex);
        }
        for &(a, b) in told_subs {
            max_ex = max_ex.max(a).max(b);
        }
        for &(c, a, b) in conj_operands {
            max_ex = max_ex.max(c).max(a).max(b);
        }
        for set in disjoint_sets {
            for &e in set {
                max_ex = max_ex.max(e);
            }
        }
        for (body, head) in dl_clauses {
            for &e in body.iter().chain(head.iter()) {
                max_ex = max_ex.max(e);
            }
        }
        for &r in &tracked_roles {
            if let Some(Some(ran)) = role_ranges.get(r as usize) {
                max_ex = max_ex.max(*ran);
            }
        }
        for &(_, f) in exist_nodes {
            max_ex = max_ex.max(f);
        }

        let mut next_marker = max_ex.saturating_add(1);
        let mut range_markers: FxHashMap<u32, Role> = FxHashMap::default();
        let mut exist_markers: FxHashMap<u32, Ex> = FxHashMap::default();
        let mut seen_exist_f: FxHashSet<Ex> = FxHashSet::default();
        let mut raw_clauses: Vec<(Vec<u32>, Vec<u32>)> = Vec::new();
        let mut keep_vars: FxHashSet<u32> = ex_to_atom.keys().copied().collect();

        // Track every `Ex` that can appear positively (in a head) in the TBox or role ranges.
        // A pairwise disjointness `x ∧ y -> ⊥` where neither `x` nor `y` is a tracked atom or
        // appears in any head (such as unfolded witness classes `w_1..w_50` of a medium minimum)
        // can only ever resolve two distinct `exist_markers`, which is always discarded.
        let mut head_vars: FxHashSet<Ex> = FxHashSet::default();

        // Add told subsumptions `a -> b`.
        for &(a, b) in told_subs {
            tick(1)?;
            if a == bottom_ex || b == top_ex || a == b {
                continue;
            }
            if b != bottom_ex {
                head_vars.insert(b);
            }
            let body = if a == top_ex { Vec::new() } else { vec![a] };
            let head = if b == bottom_ex { Vec::new() } else { vec![b] };
            raw_clauses.push((body, head));
        }
        // Add conjunction equivalences `c -> a`, `c -> b`, and `a ∧ b -> c`.
        for &(c, a, b) in conj_operands {
            tick(1)?;
            if a != top_ex && c != bottom_ex {
                if a != bottom_ex {
                    head_vars.insert(a);
                }
                raw_clauses.push((vec![c], if a == bottom_ex { Vec::new() } else { vec![a] }));
            }
            if b != top_ex && c != bottom_ex {
                if b != bottom_ex {
                    head_vars.insert(b);
                }
                raw_clauses.push((vec![c], if b == bottom_ex { Vec::new() } else { vec![b] }));
            }
            if a != bottom_ex && b != bottom_ex && c != top_ex {
                if c != bottom_ex {
                    head_vars.insert(c);
                }
                let mut body = Vec::with_capacity(2);
                if a != top_ex {
                    body.push(a);
                }
                if b != top_ex && b != a {
                    body.push(b);
                }
                raw_clauses.push((body, if c == bottom_ex { Vec::new() } else { vec![c] }));
            }
        }
        // Add propositional DL clauses.
        for (body, head) in dl_clauses {
            tick(1)?;
            if body.contains(&bottom_ex) || head.contains(&top_ex) {
                continue;
            }
            let b: Vec<u32> = body.iter().copied().filter(|&x| x != top_ex).collect();
            let h: Vec<u32> = head.iter().copied().filter(|&x| x != bottom_ex).collect();
            for &x in &h {
                head_vars.insert(x);
            }
            raw_clauses.push((b, h));
        }

        let mut markers: FxHashSet<u32> = FxHashSet::default();
        // Add range markers `M_range(r) -> ran` for tracked roles with `role_ranges[r]`.
        for &r in &tracked_roles {
            if let Some(Some(ran)) = role_ranges.get(r as usize)
                && *ran != top_ex
            {
                let m = next_marker;
                next_marker = next_marker.saturating_add(1);
                range_markers.insert(m, r);
                keep_vars.insert(m);
                markers.insert(m);
                let head = if *ran == bottom_ex {
                    Vec::new()
                } else {
                    head_vars.insert(*ran);
                    vec![*ran]
                };
                raw_clauses.push((vec![m], head));
            }
        }
        // Add pairwise disjointness `x ∧ y -> ⊥`, skipping pairs where neither endpoint is
        // tracked or positively reachable in the TBox/ranges.
        for set in disjoint_sets {
            for i in 0..set.len() {
                for j in (i + 1)..set.len() {
                    tick(1)?;
                    let (x, y) = (set[i], set[j]);
                    if x == bottom_ex || y == bottom_ex {
                        continue;
                    }
                    if x != y
                        && x != top_ex
                        && y != top_ex
                        && !ex_to_atom.contains_key(&x)
                        && !ex_to_atom.contains_key(&y)
                        && !head_vars.contains(&x)
                        && !head_vars.contains(&y)
                    {
                        continue;
                    }
                    let mut body = Vec::with_capacity(2);
                    if x != top_ex {
                        body.push(x);
                    }
                    if y != top_ex && y != x {
                        body.push(y);
                    }
                    raw_clauses.push((body, Vec::new()));
                }
            }
        }
        // Add ordinary existential filler markers `M_exist(f) -> f` for untracked fillers on tracked roles.
        for &(r, f) in exist_nodes {
            tick(1)?;
            if tracked_roles.contains(&r)
                && f != top_ex
                && f != bottom_ex
                && !ex_to_atom.contains_key(&f)
                && seen_exist_f.insert(f)
            {
                let m = next_marker;
                next_marker = next_marker.saturating_add(1);
                exist_markers.insert(m, f);
                keep_vars.insert(m);
                markers.insert(m);
                raw_clauses.push((vec![m], vec![f]));
            }
        }

        let (projected_clauses, projection_incomplete) = project_clauses_dp(
            raw_clauses,
            &keep_vars,
            Some(&markers),
            2048,
            8192,
            &mut |op| match op {
                DpOp::Tick(u) => tick(u),
                DpOp::Admit(bytes, grow) => admit(bytes, grow),
            },
        )?;

        let mut atom_subs: Vec<(u32, u32)> = Vec::new();
        let mut atom_disjoint: Vec<Vec<u32>> = Vec::new();
        let mut atom_clauses: Vec<(Vec<u32>, Vec<u32>)> = Vec::new();
        let mut ranges: Vec<(Role, FillerExpr)> = card
            .ranges
            .iter()
            .filter(|(r, _)| tracked_roles.contains(r))
            .cloned()
            .collect();
        let mut exist_filler_parts: FxHashMap<Ex, Vec<FillerExpr>> = FxHashMap::default();

        // Also keep explicit multi-way disjoint sets directly for faster pruning.
        for set in disjoint_sets {
            tick(1)?;
            let mut mapped: Vec<u32> = set
                .iter()
                .filter_map(|e| ex_to_atom.get(e).copied())
                .collect();
            mapped.sort_unstable();
            mapped.dedup();
            if mapped.len() >= 2 {
                atom_disjoint.push(mapped);
            }
        }

        // Helper to turn a marker clause `[marker, b...] -> [h...]` into a `FillerExpr`.
        let clause_to_filler = |body: &[u32], head: &[u32], marker: u32| -> Option<FillerExpr> {
            let mut disj: Vec<FillerExpr> = Vec::with_capacity(body.len() + head.len());
            for &b in body {
                if b == marker {
                    continue;
                }
                let aid = *ex_to_atom.get(&b)?;
                disj.push(FillerExpr::not(FillerExpr::Atom(aid)));
            }
            for &h in head {
                let aid = *ex_to_atom.get(&h)?;
                disj.push(FillerExpr::Atom(aid));
            }
            Some(FillerExpr::or(disj))
        };

        for (body, head) in projected_clauses {
            tick(1)?;
            // Check whether this projected clause belongs to a range marker or exist marker.
            let mut found_range: Option<(u32, Role)> = None;
            let mut found_exist: Option<(u32, Ex)> = None;
            let mut marker_count = 0usize;
            for &v in body.iter().chain(head.iter()) {
                if let Some(&r) = range_markers.get(&v) {
                    found_range = Some((v, r));
                    marker_count += 1;
                } else if let Some(&f) = exist_markers.get(&v) {
                    found_exist = Some((v, f));
                    marker_count += 1;
                }
            }
            if marker_count > 1 {
                continue;
            }
            if let Some((m, r)) = found_range {
                if body.contains(&m)
                    && let Some(expr) = clause_to_filler(&body, &head, m)
                    && expr != FillerExpr::Top
                {
                    ranges.push((r, expr));
                }
                continue;
            }
            if let Some((m, f)) = found_exist {
                if body.contains(&m)
                    && let Some(expr) = clause_to_filler(&body, &head, m)
                    && expr != FillerExpr::Top
                {
                    exist_filler_parts.entry(f).or_default().push(expr);
                }
                continue;
            }
            // Pure tracked-atom clause.
            let b_atoms: Vec<u32> = body
                .iter()
                .filter_map(|e| ex_to_atom.get(e).copied())
                .collect();
            let h_atoms: Vec<u32> = head
                .iter()
                .filter_map(|e| ex_to_atom.get(e).copied())
                .collect();
            if b_atoms.len() != body.len() || h_atoms.len() != head.len() {
                continue;
            }
            if b_atoms.len() == 1 && h_atoms.len() == 1 {
                if b_atoms[0] != h_atoms[0] {
                    atom_subs.push((b_atoms[0], h_atoms[0]));
                }
            } else if b_atoms.len() == 2 && h_atoms.is_empty() {
                let mut pair = b_atoms;
                pair.sort_unstable();
                atom_disjoint.push(pair);
            } else {
                atom_clauses.push((b_atoms, h_atoms));
            }
        }

        // Also do direct forward closure of `told_subs` / `conj_operands` from tracked atoms
        // (guaranteed complete even if DP stopped early on a complex clause) AND infer
        // nominal capacities (`atom_caps`) for atoms subsumed by nominals.
        let mut atom_caps_map: FxHashMap<u32, u64> = FxHashMap::default();
        for &aid in &card.nominal_atoms {
            atom_caps_map.insert(aid, 1);
        }
        for (&start_ex, &start_aid) in &ex_to_atom {
            tick(1)?;
            if nominal_exes.contains(&start_ex) {
                atom_caps_map
                    .entry(start_aid)
                    .and_modify(|c| *c = (*c).min(1))
                    .or_insert(1);
            }
            let mut seen: FxHashSet<Ex> = FxHashSet::default();
            let mut stack = vec![start_ex];
            seen.insert(start_ex);
            while let Some(u) = stack.pop() {
                tick(1)?;
                if u == bottom_ex {
                    atom_clauses.push((vec![start_aid], Vec::new()));
                }
                if nominal_exes.contains(&u) {
                    atom_caps_map
                        .entry(start_aid)
                        .and_modify(|c| *c = (*c).min(1))
                        .or_insert(1);
                }
                if let Some(nexts) = adj.get(&u) {
                    for &v in nexts {
                        if seen.insert(v) {
                            stack.push(v);
                            if let Some(&target_aid) = ex_to_atom.get(&v)
                                && target_aid != start_aid
                            {
                                atom_subs.push((start_aid, target_aid));
                            }
                        }
                    }
                }
            }
            // Check nominal disjunction covers `u -> N_1 ∨ ... ∨ N_k` for any `u ∈ seen`.
            for (body, head) in dl_clauses {
                if body.len() == 1
                    && seen.contains(&body[0])
                    && !head.is_empty()
                    && head.iter().all(|h| nominal_exes.contains(h))
                {
                    let cap = head.len() as u64;
                    atom_caps_map
                        .entry(start_aid)
                        .and_modify(|c| *c = (*c).min(cap))
                        .or_insert(cap);
                }
            }
        }

        // Compute `disjoint_with_atom`: all `Ex` known disjoint from each tracked atom
        // (propagated backwards along `rev_adj` so `A ⊑ ¬C` records `C` disjoint from `A` and `¬C`).
        let mut bottom_reaching: FxHashSet<Ex> = FxHashSet::default();
        bottom_reaching.insert(bottom_ex);
        {
            let mut bstack = vec![bottom_ex];
            while let Some(u) = bstack.pop() {
                tick(1)?;
                if let Some(preds) = rev_adj.get(&u) {
                    for &p in preds {
                        if bottom_reaching.insert(p) {
                            bstack.push(p);
                        }
                    }
                }
            }
        }
        let mut direct_disj_seeds: FxHashMap<u32, Vec<Ex>> = FxHashMap::default();
        for set in disjoint_sets {
            for &e in set {
                if let Some(&aid) = ex_to_atom.get(&e) {
                    let entry = direct_disj_seeds.entry(aid).or_default();
                    for &other in set {
                        if other != e {
                            entry.push(other);
                        }
                    }
                }
            }
        }
        for &(c, a, b) in conj_operands {
            if bottom_reaching.contains(&c) {
                if let Some(&aid) = ex_to_atom.get(&a) {
                    direct_disj_seeds.entry(aid).or_default().push(b);
                }
                if let Some(&aid) = ex_to_atom.get(&b) {
                    direct_disj_seeds.entry(aid).or_default().push(a);
                }
            }
        }
        for (body, head) in dl_clauses {
            if head.is_empty() && body.len() == 2 {
                if let Some(&aid) = ex_to_atom.get(&body[0]) {
                    direct_disj_seeds.entry(aid).or_default().push(body[1]);
                }
                if let Some(&aid) = ex_to_atom.get(&body[1]) {
                    direct_disj_seeds.entry(aid).or_default().push(body[0]);
                }
            }
        }
        let mut disjoint_with_atom: FxHashMap<Ex, Vec<u32>> = FxHashMap::default();
        for (aid, seeds) in direct_disj_seeds {
            let mut seen: FxHashSet<Ex> = FxHashSet::default();
            let mut stack = Vec::new();
            for s in seeds {
                if s != top_ex && s != bottom_ex && seen.insert(s) {
                    stack.push(s);
                }
            }
            while let Some(u) = stack.pop() {
                tick(1)?;
                disjoint_with_atom.entry(u).or_default().push(aid);
                if let Some(preds) = rev_adj.get(&u) {
                    for &p in preds {
                        if p != top_ex && p != bottom_ex && seen.insert(p) {
                            stack.push(p);
                        }
                    }
                }
            }
        }
        for v in disjoint_with_atom.values_mut() {
            v.sort_unstable();
            v.dedup();
        }

        // Build `filler_disj_tags`: propagate `(disjoint_set_id, member_slot)` backward along
        // `rev_adj` from every disjoint set, bottom-reaching binary conjunction, and binary
        // negative DL clause so untracked existential fillers and `DifferentIndividuals` nominals
        // preserve pairwise distinctness in O(linear) memory.
        let mut filler_disj_tags: FxHashMap<Ex, Vec<(u32, u32)>> = FxHashMap::default();
        {
            let mut next_set_id = 0u32;
            let mut tag_seeds: Vec<(u32, u32, Ex)> = Vec::new();
            let raw_seed_cnt: usize = disjoint_sets
                .iter()
                .map(Vec::len)
                .sum::<usize>()
                .saturating_add(conj_operands.len().saturating_mul(2))
                .saturating_add(dl_clauses.len().saturating_mul(2));
            take_scratch(
                raw_seed_cnt
                    .saturating_mul(size_of::<(u32, u32, Ex)>())
                    .saturating_add(hash_table_bytes(
                        raw_seed_cnt,
                        size_of::<(Ex, Vec<(u32, u32)>)>(),
                    )),
                admit,
            )?;
            for set in disjoint_sets {
                let sid = next_set_id;
                next_set_id = next_set_id.saturating_add(1);
                for (slot, &e) in set.iter().enumerate() {
                    if e != top_ex && e != bottom_ex {
                        tag_seeds.push((sid, slot as u32, e));
                    }
                }
            }
            for &(c, a, b) in conj_operands {
                if bottom_reaching.contains(&c)
                    && a != b
                    && a != top_ex
                    && b != top_ex
                    && a != bottom_ex
                    && b != bottom_ex
                {
                    let sid = next_set_id;
                    next_set_id = next_set_id.saturating_add(1);
                    tag_seeds.push((sid, 0, a));
                    tag_seeds.push((sid, 1, b));
                }
            }
            for (body, head) in dl_clauses {
                if head.is_empty()
                    && body.len() == 2
                    && body[0] != body[1]
                    && body[0] != top_ex
                    && body[1] != top_ex
                    && body[0] != bottom_ex
                    && body[1] != bottom_ex
                {
                    let sid = next_set_id;
                    next_set_id = next_set_id.saturating_add(1);
                    tag_seeds.push((sid, 0, body[0]));
                    tag_seeds.push((sid, 1, body[1]));
                }
            }
            for (sid, slot, seed_ex) in tag_seeds {
                let mut seen: FxHashSet<Ex> = FxHashSet::default();
                let mut stack = vec![seed_ex];
                seen.insert(seed_ex);
                while let Some(u) = stack.pop() {
                    tick(1)?;
                    let entry = filler_disj_tags.entry(u).or_default();
                    if entry.len() == entry.capacity() {
                        let next_cap = entry.capacity().saturating_mul(2).max(4);
                        take_scratch(next_cap.saturating_mul(size_of::<(u32, u32)>()), admit)?;
                    }
                    entry.push((sid, slot));
                    if let Some(preds) = rev_adj.get(&u) {
                        for &p in preds {
                            if p != top_ex && p != bottom_ex && seen.insert(p) {
                                stack.push(p);
                            }
                        }
                    }
                }
            }
            for v in filler_disj_tags.values_mut() {
                v.sort_unstable();
                v.dedup();
            }
        }

        // Finalize `exist_filler` from projected parts (plus `disjoint_with_atom` fallback).
        let mut exist_filler: FxHashMap<Ex, FillerExpr> = FxHashMap::default();
        for (f, parts) in exist_filler_parts {
            let expr = FillerExpr::and(parts);
            if expr != FillerExpr::Top {
                exist_filler.insert(f, expr);
            }
        }
        for &f in &seen_exist_f {
            if let Some(disj_aids) = disjoint_with_atom.get(&f) {
                let mut parts: Vec<FillerExpr> = disj_aids
                    .iter()
                    .map(|&a| FillerExpr::not(FillerExpr::Atom(a)))
                    .collect();
                if let Some(existing) = exist_filler.remove(&f) {
                    parts.push(existing);
                }
                let expr = FillerExpr::and(parts);
                if expr != FillerExpr::Top {
                    exist_filler.insert(f, expr);
                }
            }
        }

        atom_subs.sort_unstable();
        atom_subs.dedup();
        atom_disjoint.sort_unstable();
        atom_disjoint.dedup();
        atom_clauses.sort_unstable();
        atom_clauses.dedup();
        let mut atom_caps: Vec<(u32, u64)> = atom_caps_map.into_iter().collect();
        atom_caps.sort_unstable();

        // Admit universal lookup map and cloned `CardAx` fields BEFORE cloning them.
        let clone_est = card.bytes_poll(tick)?.saturating_add(hash_table_bytes(
            card.universals.len(),
            size_of::<(Ex, (Role, FillerExpr))>(),
        ));
        take_scratch(clone_est, admit)?;

        let mut universals: FxHashMap<Ex, (Role, FillerExpr)> = FxHashMap::default();
        for &(holder, role, ref forbidden) in &card.universals {
            tick(1)?;
            if tracked_roles.contains(&role) {
                universals.insert(holder, (role, forbidden.clone()));
            }
        }

        // Drop all temporary build scratch BEFORE reconciling `scratch_live` with `retained`.
        drop(adj);
        drop(rev_adj);
        drop(range_markers);
        drop(exist_markers);
        drop(seen_exist_f);
        drop(keep_vars);
        drop(bottom_reaching);

        let built = Self {
            premises: card.premises.clone(),
            by_holder,
            compact_min_holders,
            targets: card.targets.clone(),
            targets_by_role,
            target_guards,
            universals,
            subset_exists: card.subset_exists.clone(),
            ex_to_atom,
            exist_filler,
            disjoint_with_atom,
            filler_disj_tags,
            bg: QcrBackground {
                role_supers: role_supers_map,
                role_disjoint: rdis,
                role_ranges: ranges,
                atom_subs,
                atom_disjoint,
                atom_clauses,
                atom_caps,
                projection_incomplete,
            },
            tracked_roles,
        };
        let retained = built.bytes_poll(tick)?;
        if retained > scratch_live {
            admit(retained - scratch_live, true)?;
        } else if scratch_live > retained {
            admit(scratch_live - retained, false)?;
        }
        Ok((built, retained))
    }

    pub(crate) fn bytes_poll<E>(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<usize, E> {
        let mut total = self
            .premises
            .capacity()
            .saturating_mul(size_of::<CardPremise>())
            .saturating_add(hash_table_bytes(
                self.by_holder.capacity(),
                size_of::<(Ex, Vec<u32>)>(),
            ))
            .saturating_add(hash_table_bytes(
                self.compact_min_holders.capacity(),
                size_of::<Ex>(),
            ))
            .saturating_add(
                self.targets
                    .capacity()
                    .saturating_mul(size_of::<CardTarget>()),
            )
            .saturating_add(hash_table_bytes(
                self.targets_by_role.capacity(),
                size_of::<(Role, Vec<u32>)>(),
            ))
            .saturating_add(hash_table_bytes(
                self.target_guards.capacity(),
                size_of::<Ex>(),
            ))
            .saturating_add(hash_table_bytes(
                self.universals.capacity(),
                size_of::<(Ex, (Role, FillerExpr))>(),
            ))
            .saturating_add(self.subset_exists.capacity().saturating_mul(size_of::<(
                Role,
                Vec<u32>,
                Ex,
            )>()))
            .saturating_add(hash_table_bytes(
                self.ex_to_atom.capacity(),
                size_of::<(Ex, u32)>(),
            ))
            .saturating_add(hash_table_bytes(
                self.exist_filler.capacity(),
                size_of::<(Ex, FillerExpr)>(),
            ))
            .saturating_add(hash_table_bytes(
                self.disjoint_with_atom.capacity(),
                size_of::<(Ex, Vec<u32>)>(),
            ))
            .saturating_add(hash_table_bytes(
                self.filler_disj_tags.capacity(),
                size_of::<(Ex, Vec<(u32, u32)>)>(),
            ))
            .saturating_add(hash_table_bytes(
                self.tracked_roles.capacity(),
                size_of::<Role>(),
            ));

        for p in &self.premises {
            tick(1)?;
            total = total.saturating_add(p.filler.bytes());
        }
        for v in self.by_holder.values() {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<u32>()));
        }
        for t in &self.targets {
            tick(1)?;
            total = total
                .saturating_add(t.query.filler().bytes())
                .saturating_add(t.head.capacity().saturating_mul(size_of::<Ex>()));
        }
        for v in self.targets_by_role.values() {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<u32>()));
        }
        for (_, expr) in self.universals.values() {
            tick(1)?;
            total = total.saturating_add(expr.bytes());
        }
        for (_, atoms, _) in &self.subset_exists {
            tick(1)?;
            total = total.saturating_add(atoms.capacity().saturating_mul(size_of::<u32>()));
        }
        for expr in self.exist_filler.values() {
            tick(1)?;
            total = total.saturating_add(expr.bytes());
        }
        for v in self.disjoint_with_atom.values() {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<u32>()));
        }
        for v in self.filler_disj_tags.values() {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<(u32, u32)>()));
        }
        total = total.saturating_add(self.bg.bytes_poll(tick)?);
        Ok(total)
    }

    pub(crate) fn logical_bytes(&self) -> usize {
        self.premises
            .iter()
            .map(|p| size_of::<CardPremise>() + p.filler.bytes())
            .sum::<usize>()
            + self
                .by_holder
                .values()
                .map(|v| size_of::<(Ex, Vec<u32>)>() + v.len() * size_of::<u32>())
                .sum::<usize>()
            + self.compact_min_holders.len() * size_of::<Ex>()
            + self
                .targets
                .iter()
                .map(|t| size_of::<CardTarget>() + t.query.filler().bytes() + t.head.len() * 4)
                .sum::<usize>()
            + self
                .targets_by_role
                .values()
                .map(|v| size_of::<(Role, Vec<u32>)>() + v.len() * size_of::<u32>())
                .sum::<usize>()
            + self.target_guards.len() * size_of::<Ex>()
            + self
                .universals
                .values()
                .map(|(_, e)| size_of::<(Ex, (Role, FillerExpr))>() + e.bytes())
                .sum::<usize>()
            + self
                .subset_exists
                .iter()
                .map(|(_, a, _)| size_of::<(Role, Vec<u32>, Ex)>() + a.len() * size_of::<u32>())
                .sum::<usize>()
            + self.ex_to_atom.len() * size_of::<(Ex, u32)>()
            + self
                .exist_filler
                .values()
                .map(|e| size_of::<(Ex, FillerExpr)>() + e.bytes())
                .sum::<usize>()
            + self
                .disjoint_with_atom
                .values()
                .map(|v| size_of::<(Ex, Vec<u32>)>() + v.len() * size_of::<u32>())
                .sum::<usize>()
            + self
                .filler_disj_tags
                .values()
                .map(|v| size_of::<(Ex, Vec<(u32, u32)>)>() + v.len() * size_of::<(u32, u32)>())
                .sum::<usize>()
            + self.tracked_roles.len() * size_of::<Role>()
            + self.bg.logical_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_rat_handles_i128_overflow_and_floor_ceil() {
        let big = ExactInt::from_u128(u128::MAX);
        let prod = &big * &big;
        let (q, r) = prod.div_rem_pos(&big);
        assert_eq!(q, big);
        assert!(r.is_zero());

        let half = Rat::new(ExactInt::Small(1), ExactInt::Small(2));
        assert_eq!(half.floor_u128(), Some(0));
        assert_eq!(half.ceil_u128(), Some(1));
        assert!(!half.is_int());

        let neg_half = Rat::new(ExactInt::Small(-1), ExactInt::Small(2));
        assert_eq!(neg_half.floor_int(), ExactInt::Small(-1));
        assert_eq!(neg_half.ceil_int(), ExactInt::Small(0));
    }

    #[test]
    fn simplex_detects_pigeonhole_independent_of_magnitude() {
        for n in [10u128, 1_000, 100_000, 10_000_000_000] {
            let a = n * 4 / 10;
            let b = n - a - 1;
            // x0 + x1 >= n, x0 <= a, x1 <= b where a + b = n - 1 -> UNSAT
            let unsat = vec![
                LinConstraint::unit_sum(&[0, 1], Sense::Ge, n),
                LinConstraint::unit_sum(&[0], Sense::Le, a),
                LinConstraint::unit_sum(&[1], Sense::Le, b),
            ];
            assert_eq!(
                solve_ilp(2, &unsat, SolveBudget::default(), &|| false),
                IlpStatus::Unsat,
                "n={n}"
            );

            // x0 + x1 >= n, x0 <= a, x1 <= b + 1 where a + (b + 1) = n -> SAT
            let sat = vec![
                LinConstraint::unit_sum(&[0, 1], Sense::Ge, n),
                LinConstraint::unit_sum(&[0], Sense::Le, a),
                LinConstraint::unit_sum(&[1], Sense::Le, b + 1),
            ];
            match solve_ilp(2, &sat, SolveBudget::default(), &|| false) {
                IlpStatus::Sat(sol) => assert_eq!(sol[0] + sol[1], n),
                other => panic!("expected Sat for n={n}, got {other:?}"),
            }
        }
    }

    #[test]
    fn branch_and_bound_detects_odd_parity_integrality_gap_for_large_n() {
        // x0 + x1 = 100_001, x1 + x2 = 100_001, x0 + x2 = 100_001.
        // LP feasible at (50000.5, 50000.5, 50000.5), but 2*(x0+x1+x2) = 300_003 (odd) => ILP UNSAT!
        let odd = 100_001u128;
        let cons = vec![
            LinConstraint::unit_sum(&[0, 1], Sense::Eq, odd),
            LinConstraint::unit_sum(&[1, 2], Sense::Eq, odd),
            LinConstraint::unit_sum(&[0, 2], Sense::Eq, odd),
        ];
        assert_eq!(
            solve_ilp(3, &cons, SolveBudget::default(), &|| false),
            IlpStatus::Unsat
        );

        // Even sum 100_000 has exact integer solution (50_000, 50_000, 50_000).
        let even = 100_000u128;
        let cons_even = vec![
            LinConstraint::unit_sum(&[0, 1], Sense::Eq, even),
            LinConstraint::unit_sum(&[1, 2], Sense::Eq, even),
            LinConstraint::unit_sum(&[0, 2], Sense::Eq, even),
        ];
        match solve_ilp(3, &cons_even, SolveBudget::default(), &|| false) {
            IlpStatus::Sat(sol) => assert_eq!(sol, vec![50_000, 50_000, 50_000]),
            other => panic!("expected Sat, got {other:?}"),
        }
    }

    #[test]
    fn qcr_venn_region_clash_and_forced_bounds() {
        // Role 0, concepts A=0, B=1.
        // >= 100_000 r.Top, <= 40_000 r.A, <= 60_000 r.(not A) => SAT, forces >= 40_000 r.A and <= 60_000 r.(not A).
        let bg = QcrBackground::default();
        let a = FillerExpr::Atom(0);
        let not_a = FillerExpr::not(a.clone());
        let cons = vec![
            CardConstraint {
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 100_000,
            },
            CardConstraint {
                role: 0,
                filler: a.clone(),
                kind: CardKind::Max,
                n: 40_000,
            },
            CardConstraint {
                role: 0,
                filler: not_a.clone(),
                kind: CardKind::Max,
                n: 60_000,
            },
        ];
        let queries = vec![
            CardQuery::AtLeast {
                role: 0,
                filler: a.clone(),
                n: 40_000,
            },
            CardQuery::AtLeast {
                role: 0,
                filler: a.clone(),
                n: 40_001,
            },
            CardQuery::Exact {
                role: 0,
                filler: not_a,
                n: 60_000,
            },
        ];
        let res = solve_qcr(&cons, &queries, &bg, SolveBudget::default(), &|| false);
        assert_eq!(
            res,
            QcrOutcome::Sat {
                entailed: vec![0, 2],
                forced_overlap_disjs: Vec::new(),
                incomplete: None,
            }
        );

        // Tighten <= 60_000 to <= 59_999 => UNSAT!
        let mut unsat_cons = cons;
        unsat_cons[2].n = 59_999;
        let res2 = solve_qcr(&unsat_cons, &queries, &bg, SolveBudget::default(), &|| {
            false
        });
        assert_eq!(res2, QcrOutcome::Unsat);
    }

    #[test]
    fn qcr_forced_universal_and_disjoint_roles() {
        // s=0, t=1, r=2 with s <= r, t <= r, Disjoint(s, t).
        let mut bg = QcrBackground::default();
        bg.role_supers.insert(0, vec![0, 2]);
        bg.role_supers.insert(1, vec![1, 2]);
        bg.role_supers.insert(2, vec![2]);
        bg.role_disjoint.push((0, 1));
        bg.role_disjoint.push((1, 0));

        let a = FillerExpr::Atom(0);
        // >= 60_000 s.A, >= 50_000 t.A, <= 109_999 r.A => UNSAT (60k + 50k > 109,999).
        let cons = vec![
            CardConstraint {
                role: 0,
                filler: a.clone(),
                kind: CardKind::Min,
                n: 60_000,
            },
            CardConstraint {
                role: 1,
                filler: a.clone(),
                kind: CardKind::Min,
                n: 50_000,
            },
            CardConstraint {
                role: 2,
                filler: a.clone(),
                kind: CardKind::Max,
                n: 109_999,
            },
        ];
        assert_eq!(
            solve_qcr(&cons, &[], &bg, SolveBudget::default(), &|| false),
            QcrOutcome::Unsat
        );

        // >= 100_000 r.A, <= 100_000 r.Top => forces <= 0 r.(not A), i.e. forall r.A!
        let cons2 = vec![
            CardConstraint {
                role: 2,
                filler: a.clone(),
                kind: CardKind::Min,
                n: 100_000,
            },
            CardConstraint {
                role: 2,
                filler: FillerExpr::Top,
                kind: CardKind::Max,
                n: 100_000,
            },
        ];
        let q = vec![CardQuery::AtMost {
            role: 2,
            filler: FillerExpr::not(a),
            n: 0,
        }];
        assert_eq!(
            solve_qcr(&cons2, &q, &bg, SolveBudget::default(), &|| false),
            QcrOutcome::Sat {
                entailed: vec![0],
                forced_overlap_disjs: Vec::new(),
                incomplete: None,
            }
        );
    }

    #[test]
    fn ilp_matches_brute_force_across_random_systems() {
        // Deterministic LCG over 500 small 3-variable systems with Le/Ge/Eq constraints.
        let mut seed: u64 = 0x5EED_CAFE_1234_5678;
        let mut next = || -> u64 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed >> 33
        };
        for case in 0..500 {
            let nvars = 3usize;
            let ncons = (next() % 5) as usize + 1;
            let mut cons = Vec::with_capacity(ncons);
            for _ in 0..ncons {
                let mut vars = Vec::new();
                for v in 0..nvars {
                    if next() & 1 != 0 {
                        vars.push(v);
                    }
                }
                let sense = match next() % 3 {
                    0 => Sense::Le,
                    1 => Sense::Ge,
                    _ => Sense::Eq,
                };
                let rhs = u128::from(next() % 5);
                cons.push(LinConstraint::unit_sum(&vars, sense, rhs));
            }
            let max_rhs = cons.iter().map(|c| c.rhs).max().unwrap_or(0);
            // Brute force search over 0..=(max_rhs + 2).
            let cap = max_rhs + 2;
            let mut want = false;
            'outer: for x0 in 0..=cap {
                for x1 in 0..=cap {
                    for x2 in 0..=cap {
                        let x = [x0, x1, x2];
                        let ok = cons.iter().all(|c| {
                            let s: u128 = c.terms.iter().map(|&(v, _)| x[v]).sum();
                            match c.sense {
                                Sense::Le => s <= c.rhs,
                                Sense::Ge => s >= c.rhs,
                                Sense::Eq => s == c.rhs,
                            }
                        });
                        if ok {
                            want = true;
                            break 'outer;
                        }
                    }
                }
            }
            let got = solve_ilp(nvars, &cons, SolveBudget::default(), &|| false);
            match (want, got) {
                (true, IlpStatus::Sat(sol)) => {
                    // Verify returned witness satisfies every constraint.
                    for c in &cons {
                        let s: u128 = c.terms.iter().map(|&(v, _)| sol[v]).sum();
                        let ok = match c.sense {
                            Sense::Le => s <= c.rhs,
                            Sense::Ge => s >= c.rhs,
                            Sense::Eq => s == c.rhs,
                        };
                        assert!(ok, "case {case}: witness {sol:?} violated {c:?}");
                    }
                }
                (false, IlpStatus::Unsat) => {}
                (w, g) => panic!("case {case}: want sat={w}, got {g:?} for {cons:?}"),
            }
        }
    }

    #[test]
    fn solver_core_query_mixed_component_and_exhaustion_paths() {
        // 1. Core clash survives 8 extra query atoms that push combined masks to 512 > 256.
        let cons = [
            CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(0),
                kind: CardKind::Min,
                n: 100,
            },
            CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(0),
                kind: CardKind::Max,
                n: 99,
            },
        ];
        let qs: Vec<_> = (1..9)
            .map(|i| CardQuery::AtLeast {
                role: 0,
                filler: FillerExpr::Atom(i),
                n: 100,
            })
            .collect();
        let bg = QcrBackground::default();
        assert_eq!(
            solve_qcr(&cons, &qs, &bg, SolveBudget::default(), &|| false),
            QcrOutcome::Unsat
        );

        // 2. Pivot-limited query preserves already-proved queries AND reports Budget incomplete.
        let q = [
            CardQuery::AtLeast {
                role: 0,
                filler: FillerExpr::Top,
                n: 0,
            },
            CardQuery::AtMost {
                role: 0,
                filler: FillerExpr::Top,
                n: 100,
            },
        ];
        let cons_sat = [CardConstraint {
            role: 0,
            filler: FillerExpr::Top,
            kind: CardKind::Max,
            n: 100,
        }];
        let tight_piv = SolveBudget {
            max_pivots: 0,
            ..SolveBudget::default()
        };
        let got = solve_qcr(&cons_sat, &q, &bg, tight_piv, &|| false);
        assert_eq!(
            got,
            QcrOutcome::Sat {
                entailed: vec![0, 1],
                forced_overlap_disjs: Vec::new(),
                incomplete: None,
            }
        );

        // Force LP pivot exhaustion on a nontrivial query alongside an immediately proved query.
        let cons_nontrivial = [
            CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(0),
                kind: CardKind::Min,
                n: 100,
            },
            CardConstraint {
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Max,
                n: 100,
            },
        ];
        let q_mixed = [
            CardQuery::AtLeast {
                role: 0,
                filler: FillerExpr::Top,
                n: 0,
            },
            CardQuery::AtLeast {
                role: 0,
                filler: FillerExpr::Atom(0),
                n: 100,
            },
        ];
        let mut bg2 = QcrBackground::default();
        bg2.role_supers.insert(1, vec![1]);
        // Component 0 (role 0) is feasible and proves query 0; component 1 (role 1) exhausts max_regions.
        let cons_two_comp = [
            CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(0),
                kind: CardKind::Max,
                n: 10,
            },
            CardConstraint {
                role: 1,
                filler: FillerExpr::or((1..=9).map(FillerExpr::Atom).collect()),
                kind: CardKind::Min,
                n: 100,
            },
        ];
        let res_mixed = solve_qcr(
            &cons_two_comp,
            &q_mixed[..1],
            &bg2,
            SolveBudget::default(),
            &|| false,
        );
        assert_eq!(
            res_mixed,
            QcrOutcome::Sat {
                entailed: vec![0],
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Budget),
            }
        );

        // 3. Cancellation returns `QcrIncomplete::Stopped`.
        let cancelled = solve_qcr(
            &cons_nontrivial,
            &q_mixed,
            &bg,
            SolveBudget::default(),
            &|| true,
        );
        assert_eq!(
            cancelled,
            QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            }
        );

        // 4. Branch-and-bound budget exhaustion vs full refutation.
        let odd_cons =
            [[0, 1], [1, 2], [0, 2]].map(|vars| LinConstraint::unit_sum(&vars, Sense::Eq, 101));
        assert_eq!(
            solve_ilp(
                3,
                &odd_cons,
                SolveBudget {
                    max_bb_nodes: 0,
                    ..SolveBudget::default()
                },
                &|| false
            ),
            IlpStatus::Budget
        );
        assert_eq!(
            solve_ilp(
                3,
                &odd_cons,
                SolveBudget {
                    max_bb_nodes: 1,
                    ..SolveBudget::default()
                },
                &|| false
            ),
            IlpStatus::Budget
        );
        assert_eq!(
            solve_ilp(3, &odd_cons, SolveBudget::default(), &|| false),
            IlpStatus::Unsat
        );
    }

    #[test]
    fn solver_inherited_role_disjointness_and_self_disjoint_role() {
        let mut bg = QcrBackground::default();
        bg.role_supers.insert(0, vec![0, 2, 3]);
        bg.role_supers.insert(1, vec![1, 2, 4]);
        bg.role_supers.insert(2, vec![2]);
        bg.role_disjoint.push((3, 4));
        let cons = [
            CardConstraint {
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 100,
            },
            CardConstraint {
                role: 1,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 100,
            },
            CardConstraint {
                role: 2,
                filler: FillerExpr::Top,
                kind: CardKind::Max,
                n: 199,
            },
        ];
        assert_eq!(
            solve_qcr(&cons, &[], &bg, SolveBudget::default(), &|| false),
            QcrOutcome::Unsat
        );

        // Role 5 inherits both 3 and 4 which are disjoint -> role 5 must be empty.
        bg.role_supers.insert(5, vec![3, 4, 5]);
        let self_disj = [CardConstraint {
            role: 5,
            filler: FillerExpr::Top,
            kind: CardKind::Min,
            n: 1,
        }];
        assert_eq!(
            solve_qcr(&self_disj, &[], &bg, SolveBudget::default(), &|| false),
            QcrOutcome::Unsat
        );
    }

    #[test]
    fn solver_integer_entailment_for_multi_group_lp_gaps() {
        for groups in [2u32, 4] {
            let mut bg = QcrBackground::default();
            bg.atom_disjoint.push((0..3 * groups).collect());
            let mut cons = Vec::new();
            for i in 0..groups {
                for (a, b) in [(0, 1), (1, 2), (0, 2)] {
                    cons.push(CardConstraint {
                        role: 0,
                        filler: FillerExpr::or(vec![
                            FillerExpr::Atom(3 * i + a),
                            FillerExpr::Atom(3 * i + b),
                        ]),
                        kind: CardKind::Min,
                        n: 101,
                    });
                }
            }
            let n = u64::from(152 * groups);
            cons.push(CardConstraint {
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Max,
                n,
            });
            let qs = [
                CardQuery::Exact {
                    role: 0,
                    filler: FillerExpr::Top,
                    n,
                },
                CardQuery::AtLeast {
                    role: 0,
                    filler: FillerExpr::Top,
                    n,
                },
            ];
            let got = solve_qcr(&cons, &qs, &bg, SolveBudget::default(), &|| false);
            assert_eq!(
                got,
                QcrOutcome::Sat {
                    entailed: vec![0, 1],
                    forced_overlap_disjs: Vec::new(),
                    incomplete: None,
                },
                "groups={groups} must entail both Exact({n}) and AtLeast({n})"
            );
        }
    }

    #[test]
    fn solver_hooks_admit_and_release_cleanly_on_success_and_refusal() {
        struct CapHooks {
            limit: usize,
            held: usize,
            peak: usize,
            polls: usize,
        }
        impl SolveHooks for CapHooks {
            fn grow(&mut self, bytes: usize) -> bool {
                let Some(next) = self.held.checked_add(bytes) else {
                    return false;
                };
                if next > self.limit {
                    return false;
                }
                self.held = next;
                self.peak = self.peak.max(self.held);
                true
            }
            fn release(&mut self, bytes: usize) {
                self.held = self.held.saturating_sub(bytes);
            }
            fn poll_work(&mut self, units: usize) -> bool {
                self.polls += units;
                false
            }
        }

        // Odd-parity branching system: verify peak > 0 and held == 0 on return,
        // and verify refusal when limit < peak returns Stopped with held == 0.
        let odd_cons =
            [[0, 1], [1, 2], [0, 2]].map(|vars| LinConstraint::unit_sum(&vars, Sense::Eq, 101));
        let mut ample = CapHooks {
            limit: usize::MAX,
            held: 0,
            peak: 0,
            polls: 0,
        };
        assert_eq!(
            solve_ilp_with_hooks(3, &odd_cons, SolveBudget::default(), &mut ample),
            IlpStatus::Unsat
        );
        assert_eq!(ample.held, 0, "all scratch must be released after solve");
        assert!(ample.peak > 0, "branching solve must admit its scratch");
        assert!(ample.polls > 0, "solve must poll work");

        let mut tight = CapHooks {
            limit: ample.peak / 2,
            held: 0,
            peak: 0,
            polls: 0,
        };
        assert_eq!(
            solve_ilp_with_hooks(3, &odd_cons, SolveBudget::default(), &mut tight),
            IlpStatus::Stopped
        );
        assert_eq!(tight.held, 0, "all scratch must be released on refusal");
        assert!(
            tight.peak <= tight.limit,
            "must refuse before exceeding cap"
        );
    }

    #[test]
    fn signed_ilp_against_brute_force_and_u128_max_boundary() {
        let mut state = 7048331679212328087u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 33) as usize
        };
        for case in 0..1000 {
            let mut cons: Vec<_> = (0..3)
                .map(|i| LinConstraint::unit_sum(&[i], Sense::Le, 4))
                .collect();
            for _ in 0..1 + next() % 8 {
                let terms = (0..3)
                    .map(|i| (i, (next() % 7) as i64 - 3))
                    .filter(|&(_, k)| k != 0)
                    .collect();
                let sense = [Sense::Le, Sense::Ge, Sense::Eq][next() % 3];
                cons.push(LinConstraint {
                    terms,
                    sense,
                    rhs: (next() % 12) as u128,
                });
            }
            let valid = |x: &[u128]| {
                cons.iter().all(|c| {
                    let sum: i128 = c
                        .terms
                        .iter()
                        .map(|&(i, k)| x[i] as i128 * i128::from(k))
                        .sum();
                    match c.sense {
                        Sense::Le => sum <= c.rhs as i128,
                        Sense::Ge => sum >= c.rhs as i128,
                        Sense::Eq => sum == c.rhs as i128,
                    }
                })
            };
            let expected = (0..=4).any(|a| (0..=4).any(|b| (0..=4).any(|c| valid(&[a, b, c]))));
            match (
                expected,
                solve_ilp(3, &cons, SolveBudget::default(), &|| false),
            ) {
                (true, IlpStatus::Sat(x)) => {
                    assert!(valid(&x), "case {case}: invalid witness {x:?}")
                }
                (false, IlpStatus::Unsat) => {}
                (want, got) => panic!("case {case}: expected feasible={want}, got {got:?}"),
            }
        }

        let odd = [[0, 1], [1, 2], [0, 2]]
            .map(|vars| LinConstraint::unit_sum(&vars, Sense::Eq, u128::MAX));
        assert_eq!(
            solve_ilp(3, &odd, SolveBudget::default(), &|| false),
            IlpStatus::Unsat
        );
        let even = [[0, 1], [1, 2], [0, 2]]
            .map(|vars| LinConstraint::unit_sum(&vars, Sense::Eq, u128::MAX - 1));
        assert_eq!(
            solve_ilp(3, &even, SolveBudget::default(), &|| false),
            IlpStatus::Sat(vec![u128::MAX / 2; 3])
        );
    }

    #[test]
    fn card_ix_build_admitted_refuses_before_quadratic_role_pairs() {
        use crate::classify::numeric::tests::{admit_add, admit_begin, admit_end, measure};

        let card = CardAx {
            premises: vec![CardPremise {
                holder: 2,
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 100,
            }],
            ..CardAx::default()
        };
        let supers: Vec<Vec<Role>> = (0..500)
            .map(|r| if r < 2 { vec![r] } else { vec![0, 1, r] })
            .collect();
        let nom = FxHashSet::default();

        // 1. Immediate refusal on first admission request must happen before ANY heap growth.
        let (res, peak_before_first) = measure(|| {
            CardIx::build_admitted(
                &card,
                &supers,
                &[(0, 1)],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &nom,
                64,
                &mut |_| Ok(()),
                &mut |_, _| Err(()),
            )
        });
        assert!(res.is_err(), "must refuse on first admission request");
        assert_eq!(
            peak_before_first.peak, 0,
            "CardIx::build_admitted allocated {} bytes before its first admission",
            peak_before_first.peak
        );

        // 2. Cap below quadratic inherited role-disjointness pair table (250k pairs * 8 B = 2 MiB)
        //    must refuse BEFORE materializing the table with zero unadmitted overrun.
        let cap = 128 * 1024usize;
        let mut held = 0usize;
        admit_begin();
        let (capped_res, capped_peak) = measure(|| {
            CardIx::build_admitted(
                &card,
                &supers,
                &[(0, 1)],
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                &nom,
                64,
                &mut |_| Ok(()),
                &mut |bytes, grow| {
                    if grow {
                        let next = held.saturating_add(bytes);
                        if next > cap {
                            return Err(());
                        }
                        held = next;
                        admit_add(bytes as isize);
                    } else {
                        held = held.saturating_sub(bytes);
                        admit_add(-(bytes as isize));
                    }
                    Ok(())
                },
            )
        });
        let (_admitted, over) = admit_end();
        assert!(
            capped_res.is_err(),
            "tight cap {cap} must refuse before 2 MiB quadratic role-pair growth"
        );
        assert!(
            capped_peak.peak <= cap,
            "measured peak {} exceeded cap {cap}",
            capped_peak.peak
        );
        assert_eq!(
            over, 0,
            "{over} unadmitted live bytes during capped CardIx build"
        );
    }

    #[test]
    fn solve_ilp_u128_max_pair_peaks_stay_within_hook_cap() {
        use crate::classify::numeric::tests::{admit_add, admit_begin, admit_end, measure};

        struct CountingHooks {
            cap: Option<usize>,
            held: usize,
            peak: usize,
        }
        impl SolveHooks for CountingHooks {
            fn grow(&mut self, bytes: usize) -> bool {
                let Some(next) = self.held.checked_add(bytes) else {
                    return false;
                };
                if self.cap.is_some_and(|c| next > c) {
                    return false;
                }
                self.held = next;
                self.peak = self.peak.max(next);
                admit_add(bytes as isize);
                true
            }
            fn release(&mut self, bytes: usize) {
                self.held = self.held.saturating_sub(bytes);
                admit_add(-(bytes as isize));
            }
            fn poll_work(&mut self, _: usize) -> bool {
                false
            }
        }

        for delta in [0u128, 1u128] {
            let constraints = [[0, 1], [1, 2], [0, 2]]
                .map(|vars| LinConstraint::unit_sum(&vars, Sense::Eq, u128::MAX - delta));
            let mut hooks = CountingHooks {
                cap: None,
                held: 0,
                peak: 0,
            };
            admit_begin();
            let (status, measured_peak) = measure(|| {
                solve_ilp_with_hooks(3, &constraints, SolveBudget::default(), &mut hooks)
            });
            let (admitted, over) = admit_end();
            assert_eq!(hooks.held, 0, "delta={delta}: remaining credit must be 0");
            assert_eq!(
                over, 0,
                "delta={delta}: {over} live bytes exceeded {admitted} admitted during ILP"
            );
            assert!(
                measured_peak.peak <= hooks.peak,
                "delta={delta}: actual peak {} > admitted peak {}",
                measured_peak.peak,
                hooks.peak
            );

            // Re-run with hard cap equal to admitted peak: must match status and stay within cap.
            let cap = hooks.peak;
            let mut capped = CountingHooks {
                cap: Some(cap),
                held: 0,
                peak: 0,
            };
            admit_begin();
            let (capped_status, capped_peak) = measure(|| {
                solve_ilp_with_hooks(3, &constraints, SolveBudget::default(), &mut capped)
            });
            let (_, capped_over) = admit_end();
            assert_eq!(capped_status, status);
            assert_eq!(capped.held, 0);
            assert_eq!(capped_over, 0);
            assert!(
                capped_peak.peak <= cap,
                "delta={delta}: capped allocator peak {} exceeded cap {cap}",
                capped_peak.peak
            );

            // Drop any returned witness outside `measure` (already dropped inside above via drop).
            drop(status);
            drop(capped_status);
        }
    }
}
