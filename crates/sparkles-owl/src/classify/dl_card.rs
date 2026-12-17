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

use super::index::{Ex, Role, RoleDisjointGroup, RoleDisjointIndex};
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

    fn into_negated(self) -> Self {
        match self {
            Self::Small(v) => match v.checked_neg() {
                Some(n) => Self::Small(n),
                None => Self::Big {
                    neg: false,
                    limbs: vec![0, 1u64 << 63],
                },
            },
            Self::Big { neg, limbs } => Self::from_mag(!neg, limbs),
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

impl Neg for Rat {
    type Output = Rat;
    fn neg(self) -> Rat {
        Rat {
            num: self.num.into_negated(),
            den: self.den,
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
        .saturating_add(32)
}

#[inline]
fn min_vec_cap<T>() -> usize {
    let s = size_of::<T>();
    if s == 1 {
        8
    } else if s <= 1024 {
        4
    } else {
        1
    }
}

/// Admits growth for pushing 1 element into `v`, covering both old and new buffers across
/// reallocation. Returns `Some(old_cap_bytes_to_release_after_push)` or `None` if refused.
#[inline]
fn admit_vec_push<T>(v: &Vec<T>, hooks: &mut HookTracker<'_>) -> Option<usize> {
    if v.len() < v.capacity() {
        return Some(0);
    }
    let old_cap = v.capacity();
    let new_cap = old_cap.saturating_mul(2).max(min_vec_cap::<T>());
    let new_bytes = new_cap.checked_mul(size_of::<T>())?;
    if !hooks.take(new_bytes) {
        return None;
    }
    Some(old_cap.saturating_mul(size_of::<T>()))
}

/// Admits growth for reserving `add` more elements into `v`, covering both old and new
/// buffers across reallocation.
#[inline]
fn admit_vec_reserve<T>(v: &Vec<T>, add: usize, hooks: &mut HookTracker<'_>) -> Option<usize> {
    let need_len = v.len().checked_add(add)?;
    if need_len <= v.capacity() {
        return Some(0);
    }
    let old_cap = v.capacity();
    let new_cap = old_cap
        .saturating_mul(2)
        .max(need_len)
        .max(min_vec_cap::<T>());
    let new_bytes = new_cap.checked_mul(size_of::<T>())?;
    if !hooks.take(new_bytes) {
        return None;
    }
    Some(old_cap.saturating_mul(size_of::<T>()))
}

/// Admits hash-table growth for inserting 1 new entry into a map/set of length `cur_len`,
/// covering both old and new tables during rehash. Returns `Some(old_table_bytes)` to
/// release AFTER the insertion, or `None` if refused.
#[inline]
fn admit_map_grow<K, V>(
    cur_len: usize,
    tracked_cap: &mut usize,
    tracked_bytes: &mut usize,
    hooks: &mut HookTracker<'_>,
) -> Option<usize> {
    let next_len = cur_len.saturating_add(1);
    if next_len <= *tracked_cap {
        return Some(0);
    }
    let new_bytes = hash_table_bytes(next_len, size_of::<(K, V)>());
    if !hooks.take(new_bytes) {
        return None;
    }
    let old_bytes = *tracked_bytes;
    let buckets = ((next_len.saturating_mul(8)) / 7)
        .saturating_add(1)
        .next_power_of_two()
        .max(4);
    *tracked_cap = (buckets.saturating_mul(7)) / 8;
    *tracked_bytes = new_bytes;
    Some(old_bytes)
}

/// Atomically transfers a rational cell `*cell = next_val` with zero unbooked window:
/// when `next_val` requires more heap limbs than `*cell`, keeps `delta` out of `op_scratch`
/// (taking only `delta.saturating_sub(op_scratch)` if needed) and releases only the leftover
/// AFTER overwriting `*cell`; when `next_val` shrinks, overwrites `*cell` BEFORE releasing
/// `op_scratch + (old_h - new_h)`.
#[inline]
fn transfer_rat_cell(
    cell: &mut Rat,
    next_val: Rat,
    op_scratch: usize,
    limb_bytes: &mut usize,
    hooks: &mut HookTracker<'_>,
) -> bool {
    let old_h = cell.heap_bytes();
    let new_h = next_val.heap_bytes();
    if new_h > old_h {
        let delta = new_h - old_h;
        if delta > op_scratch && !hooks.take(delta - op_scratch) {
            drop(next_val);
            hooks.release(op_scratch);
            return false;
        }
        *cell = next_val;
        *limb_bytes = limb_bytes.saturating_add(delta);
        if op_scratch > delta {
            hooks.release(op_scratch - delta);
        }
    } else {
        *cell = next_val;
        let back = old_h - new_h;
        *limb_bytes = limb_bytes.saturating_sub(back);
        hooks.release(op_scratch.saturating_add(back));
    }
    true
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

    /// Consumes the tracker without releasing currently held credit, returning the
    /// retained byte count to the caller so live result buffers stay admitted across return.
    #[inline]
    fn into_held(mut self) -> usize {
        let h = self.held;
        self.held = 0;
        h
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
                for (ci, (oc, rc)) in obj.iter_mut().zip(rows[i].iter()).enumerate() {
                    if ci.is_multiple_of(16) && hooks.poll(width.saturating_sub(ci).min(16)) {
                        drop(obj);
                        drop(rows);
                        drop(basis);
                        hooks.release_to(entry_mark);
                        return Err(LpStatus::Stopped);
                    }
                    if !rc.is_zero() {
                        let op_scratch = oc.binop_scratch(rc);
                        if !hooks.take(op_scratch) {
                            drop(obj);
                            drop(rows);
                            drop(basis);
                            hooks.release_to(entry_mark);
                            return Err(LpStatus::Stopped);
                        }
                        let next_val = &*oc - rc;
                        if !transfer_rat_cell(oc, next_val, op_scratch, &mut limb_bytes, hooks) {
                            drop(obj);
                            drop(rows);
                            drop(basis);
                            hooks.release_to(entry_mark);
                            return Err(LpStatus::Stopped);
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
            if i > 0 && i.is_multiple_of(16) && hooks.poll(1) {
                drop(keep_row);
                drop(rows);
                drop(basis);
                hooks.release_to(entry_mark);
                return Err(LpStatus::Stopped);
            }
            if keep_row[i] {
                for (ci, cell) in row[..real_cols].iter().enumerate() {
                    if ci.is_multiple_of(32) && ci > 0 && hooks.poll(1) {
                        drop(keep_row);
                        drop(rows);
                        drop(basis);
                        hooks.release_to(entry_mark);
                        return Err(LpStatus::Stopped);
                    }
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
        let mut stopped = false;
        let mut copy_ops = 0usize;
        for (i, row) in rows.into_iter().enumerate() {
            if i > 0 && i.is_multiple_of(16) && hooks.poll(1) {
                stopped = true;
                break;
            }
            if !keep_row[i] {
                continue;
            }
            let mut r = Vec::with_capacity(clean_width);
            for cell in &row[..real_cols] {
                copy_ops += 1;
                if copy_ops.is_multiple_of(32) && hooks.poll(1) {
                    stopped = true;
                    break;
                }
                r.push(cell.clone());
            }
            if stopped {
                drop(r);
                break;
            }
            r.push(row[total_cols].clone());
            clean_rows.push(r);
            clean_basis.push(basis[i]);
        }
        drop(keep_row);
        drop(basis);
        if stopped {
            drop(clean_rows);
            drop(clean_basis);
            hooks.release_to(entry_mark);
            return Err(LpStatus::Stopped);
        }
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
                    let next_val = &*cell / &pval;
                    if !transfer_rat_cell(cell, next_val, op_scratch, limb_bytes, hooks) {
                        drop(pval);
                        hooks.release(pval_heap);
                        return false;
                    }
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
                    let delta = &factor * &prow[c];
                    let next_val = &row[c] - &delta;
                    drop(delta);
                    if !transfer_rat_cell(&mut row[c], next_val, op_scratch, limb_bytes, hooks) {
                        drop(factor);
                        hooks.release(f_heap);
                        drop(prow);
                        hooks.release(prow_bytes);
                        return false;
                    }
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
                    let delta = &factor * &prow[c];
                    let next_val = &obj_row[c] - &delta;
                    drop(delta);
                    if !transfer_rat_cell(&mut obj_row[c], next_val, op_scratch, limb_bytes, hooks)
                    {
                        drop(factor);
                        hooks.release(f_heap);
                        drop(prow);
                        hooks.release(prow_bytes);
                        return false;
                    }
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
            let mut enter = 0;
            while enter < ncols && !obj[enter].is_neg() {
                enter += 1;
                if enter.is_multiple_of(32) && hooks.poll(32) {
                    return SimplexLoop::Stopped;
                }
            }
            if enter == ncols {
                return SimplexLoop::Optimal;
            }
            if *pivots_left == 0 {
                return SimplexLoop::Budget;
            }
            *pivots_left -= 1;
            // Minimum ratio test with Bland's tie-break (smallest basic variable index).
            let mut best: Option<(usize, Rat)> = None;
            let mut best_heap = 0usize;
            for (i, row) in rows.iter().enumerate() {
                if i.is_multiple_of(32) && hooks.poll((rows.len() - i).min(32)) {
                    drop(best);
                    hooks.release(best_heap);
                    return SimplexLoop::Stopped;
                }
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
                        let delta = new_h - best_heap;
                        if delta > op_scratch && !hooks.take(delta - op_scratch) {
                            drop(ratio);
                            hooks.release(op_scratch);
                            drop(best);
                            hooks.release(best_heap);
                            return SimplexLoop::Stopped;
                        }
                        best = Some((i, ratio));
                        best_heap = new_h;
                        if op_scratch > delta {
                            hooks.release(op_scratch - delta);
                        }
                    } else {
                        let back = best_heap - new_h;
                        best = Some((i, ratio));
                        best_heap = new_h;
                        hooks.release(op_scratch.saturating_add(back));
                    }
                } else {
                    drop(ratio);
                    hooks.release(op_scratch);
                }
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

    /// Read a sparse signed unit sum directly. The feasible basis stays
    /// immutable until a negative reduced cost actually requires a pivot.
    fn minimize(
        &self,
        vars: &[usize],
        coefficient: i64,
        max_pivots: usize,
        hooks: &mut HookTracker<'_>,
    ) -> LpStatus {
        if hooks.poll(1) {
            return LpStatus::Stopped;
        }
        if self.rows.is_empty() {
            // Unconstrained non-negative variables: unbounded if any coeff < 0, else 0.
            if coefficient < 0 && !vars.is_empty() {
                return LpStatus::Unbounded;
            }
            return LpStatus::Optimal(Rat::ZERO);
        }
        let entry_mark = hooks.held();
        let Some(width) = self.real_cols.checked_add(1) else {
            return LpStatus::Stopped;
        };
        let obj_bytes = match width.checked_mul(size_of::<Rat>()) {
            Some(b) => b,
            None => return LpStatus::Stopped,
        };
        if !hooks.take(obj_bytes) {
            return LpStatus::Stopped;
        }
        let mut obj = vec![Rat::ZERO; width];
        let mut limb_bytes = 0usize;
        for (i, &v) in vars.iter().enumerate() {
            if i.is_multiple_of(32) && hooks.poll((vars.len() - i).min(32)) {
                drop(obj);
                hooks.release_to(entry_mark);
                return LpStatus::Stopped;
            }
            debug_assert!(v < self.nvars);
            let addend = Rat::from_i128(i128::from(coefficient));
            let op_scratch = obj[v].binop_scratch(&addend);
            if op_scratch > 0 && !hooks.take(op_scratch) {
                drop(obj);
                hooks.release_to(entry_mark);
                return LpStatus::Stopped;
            }
            let next_val = &obj[v] + &addend;
            if !transfer_rat_cell(&mut obj[v], next_val, op_scratch, &mut limb_bytes, hooks) {
                drop(obj);
                hooks.release_to(entry_mark);
                return LpStatus::Stopped;
            }
        }
        // Eliminate basic variables from the objective row.
        for (i, &b) in self.basis.iter().enumerate() {
            if i.is_multiple_of(32) && hooks.poll((self.basis.len() - i).min(32)) {
                drop(obj);
                hooks.release_to(entry_mark);
                return LpStatus::Stopped;
            }
            if !obj[b].is_zero() {
                let f_heap = obj[b].heap_bytes();
                if f_heap > 0 && !hooks.take(f_heap) {
                    drop(obj);
                    hooks.release_to(entry_mark);
                    return LpStatus::Stopped;
                }
                let factor = obj[b].clone();
                for (ci, (oc, rc)) in obj.iter_mut().zip(self.rows[i].iter()).enumerate() {
                    if ci.is_multiple_of(16) && hooks.poll(width.saturating_sub(ci).min(16)) {
                        drop(factor);
                        drop(obj);
                        hooks.release_to(entry_mark);
                        return LpStatus::Stopped;
                    }
                    if !rc.is_zero() {
                        let op_scratch = oc.mul_sub_scratch(&factor, rc);
                        if !hooks.take(op_scratch) {
                            drop(factor);
                            drop(obj);
                            hooks.release_to(entry_mark);
                            return LpStatus::Stopped;
                        }
                        let delta = &factor * rc;
                        let next_val = &*oc - &delta;
                        drop(delta);
                        if !transfer_rat_cell(oc, next_val, op_scratch, &mut limb_bytes, hooks) {
                            drop(factor);
                            drop(obj);
                            hooks.release_to(entry_mark);
                            return LpStatus::Stopped;
                        }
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

        let status = (|| {
            for chunk in obj[..self.real_cols].chunks(32) {
                if hooks.poll(chunk.len()) {
                    return SimplexLoop::Stopped;
                }
                if chunk.iter().any(Rat::is_neg) {
                    if max_pivots == 0 {
                        return SimplexLoop::Budget;
                    }
                    return self.pivot_objective(&mut obj, max_pivots, &mut limb_bytes, hooks);
                }
            }
            SimplexLoop::Optimal
        })();
        let (result, retained_val_bytes) = match status {
            SimplexLoop::Optimal => {
                // Move out of `obj` before negating so no limb copy overlaps with `obj`,
                // and keep the returned rational's heap limbs charged on `hooks` until the
                // caller drops it.
                let moved = std::mem::replace(&mut obj[self.real_cols], Rat::ZERO);
                if matches!(moved.num, ExactInt::Small(i128::MIN)) && !hooks.take(16) {
                    drop(moved);
                    drop(obj);
                    hooks.release_to(entry_mark);
                    return LpStatus::Stopped;
                }
                let value = -moved;
                let vb = value.heap_bytes();
                (LpStatus::Optimal(value), vb)
            }
            SimplexLoop::Unbounded => (LpStatus::Unbounded, 0),
            SimplexLoop::Budget => (LpStatus::Budget, 0),
            SimplexLoop::Stopped => (LpStatus::Stopped, 0),
        };
        drop(obj);
        hooks.release_to(entry_mark.saturating_add(retained_val_bytes));
        result
    }
    /// Admit and copy the mutable fallback in bounded chunks. The caller
    /// releases the entire workspace after these rows go out of scope.
    fn pivot_objective(
        &self,
        obj: &mut [Rat],
        mut pivots: usize,
        limb_bytes: &mut usize,
        hooks: &mut HookTracker<'_>,
    ) -> SimplexLoop {
        let Some(headers) = self
            .rows
            .len()
            .checked_mul(size_of::<Vec<Rat>>() + size_of::<usize>())
        else {
            return SimplexLoop::Stopped;
        };
        if !hooks.take(headers) {
            return SimplexLoop::Stopped;
        }
        let mut basis = Vec::with_capacity(self.rows.len());
        let mut rows = Vec::with_capacity(self.rows.len());
        for (row, &basic) in self.rows.iter().zip(&self.basis) {
            let Some(bytes) = row.len().checked_mul(size_of::<Rat>()) else {
                return SimplexLoop::Stopped;
            };
            if !hooks.take(bytes) {
                return SimplexLoop::Stopped;
            }
            let mut copy = Vec::with_capacity(row.len());
            for chunk in row.chunks(32) {
                if hooks.poll(chunk.len()) {
                    return SimplexLoop::Stopped;
                }
                for cell in chunk {
                    let bytes = cell.heap_bytes();
                    if !hooks.take(bytes) {
                        return SimplexLoop::Stopped;
                    }
                    *limb_bytes += bytes;
                    copy.push(cell.clone());
                }
            }
            rows.push(copy);
            basis.push(basic);
        }
        Self::simplex_loop(
            &mut rows,
            &mut basis,
            obj,
            self.real_cols,
            &mut pivots,
            limb_bytes,
            hooks,
        )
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
                        let delta = new_h - best_frac_heap;
                        if delta > op_scratch && !hooks.take(delta - op_scratch) {
                            drop(d);
                            hooks.release(op_scratch);
                            drop(best_frac);
                            drop(sol);
                            drop(cur);
                            drop(stack);
                            hooks.release_to(entry_mark);
                            return IlpStatus::Stopped;
                        }
                        best_frac = Some((v, d));
                        best_frac_heap = new_h;
                        if op_scratch > delta {
                            hooks.release(op_scratch - delta);
                        }
                    } else {
                        let back = best_frac_heap - new_h;
                        best_frac = Some((v, d));
                        best_frac_heap = new_h;
                        hooks.release(op_scratch.saturating_add(back));
                    }
                } else {
                    drop(d);
                    hooks.release(op_scratch);
                }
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
            // Keep `int_sol_bytes` charged on `hooks` so callers own live witness credit
            // without a nonterminal release deficit.
            hooks.release_to(entry_mark.saturating_add(int_sol_bytes));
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
    let mark = hooks.held();
    let res = match tab.minimize(vars, 1, max_pivots, hooks) {
        LpStatus::Optimal(value) => {
            let out = if value.is_neg() {
                LpMinResult::Val(0)
            } else {
                let op_scratch = value.binop_scratch(&Rat::ONE);
                if op_scratch > 0 && !hooks.take(op_scratch) {
                    LpMinResult::Stopped
                } else {
                    match value.ceil_u128() {
                        Some(v) => LpMinResult::Val(v),
                        None => LpMinResult::Budget,
                    }
                }
            };
            drop(value);
            out
        }
        LpStatus::Unbounded => LpMinResult::Val(0),
        LpStatus::Budget | LpStatus::Infeasible => LpMinResult::Budget,
        LpStatus::Stopped => LpMinResult::Stopped,
    };
    hooks.release_to(mark);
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
    let mark = hooks.held();
    let res = match tab.minimize(vars, -1, max_pivots, hooks) {
        LpStatus::Optimal(value) => {
            let need_neg = if matches!(value.num, ExactInt::Small(i128::MIN)) {
                16
            } else {
                0
            };
            let op_scratch = value.binop_scratch(&Rat::ONE).saturating_add(need_neg);
            if op_scratch > 0 && !hooks.take(op_scratch) {
                LpMaxResult::Stopped
            } else {
                let max_val = -value;
                if max_val.is_neg() {
                    LpMaxResult::Finite(0)
                } else {
                    match max_val.floor_u128() {
                        Some(v) => LpMaxResult::Finite(v),
                        None => LpMaxResult::Budget,
                    }
                }
            }
        }
        LpStatus::Unbounded => LpMaxResult::Unbounded,
        LpStatus::Budget | LpStatus::Infeasible => LpMaxResult::Budget,
        LpStatus::Stopped => LpMaxResult::Stopped,
    };
    hooks.release_to(mark);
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

    /// Inserts unique concept atoms into sorted `out` with pre-admission through `hooks`.
    /// Returns `Ok(true)` if all atoms fit within `max_atoms`, `Ok(false)` if `max_atoms`
    /// would be exceeded, or `Err(())` if `hooks` refused memory or stopped.
    fn collect_atoms_unique_admitted(
        &self,
        out: &mut Vec<u32>,
        max_atoms: Option<usize>,
        hooks: &mut HookTracker<'_>,
    ) -> Result<bool, ()> {
        match self {
            FillerExpr::Top | FillerExpr::Bot => Ok(true),
            FillerExpr::Atom(a) => match out.binary_search(a) {
                Ok(_) => Ok(true),
                Err(pos) => {
                    if max_atoms.is_some_and(|m| out.len() >= m) {
                        return Ok(false);
                    }
                    let Some(old_b) = admit_vec_push(out, hooks) else {
                        return Err(());
                    };
                    out.insert(pos, *a);
                    hooks.release(old_b);
                    Ok(true)
                }
            },
            FillerExpr::Not(x) => x.collect_atoms_unique_admitted(out, max_atoms, hooks),
            FillerExpr::And(xs) | FillerExpr::Or(xs) => {
                for x in xs {
                    if !x.collect_atoms_unique_admitted(out, max_atoms, hooks)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    /// Zero-allocation check whether this filler references any atom absent from sorted `known`.
    fn has_atom_outside(&self, known: &[u32]) -> bool {
        match self {
            FillerExpr::Top | FillerExpr::Bot => false,
            FillerExpr::Atom(a) => known.binary_search(a).is_err(),
            FillerExpr::Not(x) => x.has_atom_outside(known),
            FillerExpr::And(xs) | FillerExpr::Or(xs) => {
                xs.iter().any(|x| x.has_atom_outside(known))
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
    /// Projected object-role disjointness groups over the tracked superrole closure
    /// (multiplicity preserved, groups with `< 2` surviving positions dropped).
    pub(crate) role_disjoint: Vec<RoleDisjointGroup>,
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
                        .saturating_mul(size_of::<RoleDisjointGroup>()),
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
        for g in &self.role_disjoint {
            tick(1)?;
            total = total.saturating_add(g.capacity().saturating_mul(size_of::<(Role, bool)>()));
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
            + self
                .role_disjoint
                .iter()
                .map(|g| size_of::<RoleDisjointGroup>() + g.len() * size_of::<(Role, bool)>())
                .sum::<usize>()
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

/// Pre-interned signed filler-cube existential `(role, pos_atoms, neg_atoms, exist_ex)`:
/// both `pos_atoms` and `neg_atoms` are sorted deduplicated atom IDs with `pos ∩ neg = ∅`,
/// representing `∃role.(⋀_{a ∈ pos} a ⊓ ⋀_{b ∈ neg} ¬b)`.
pub(crate) type SignedOverlap = (Role, Vec<u32>, Vec<u32>, Ex);

/// Full pairwise-distinctness graph over active single-successor witnesses
/// (`Node::Exist` and rooted `r(x, c)` edges).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WitnessGraph {
    /// Each vertex is one witness `(role, filler)`.
    pub(crate) witnesses: Vec<(Role, FillerExpr)>,
    /// Undirected edges `(i, j)` with `i < j` between provably distinct witnesses.
    pub(crate) edges: Vec<(usize, usize)>,
    /// Set when edge scanning hit a safety cap on very large witness sets; prevents
    /// certifying `Sat` as complete unless verified without abstraction.
    pub(crate) abstracted: bool,
}

impl WitnessGraph {
    pub(crate) fn is_empty(&self) -> bool {
        self.witnesses.is_empty() && self.edges.is_empty() && !self.abstracted
    }
}

/// Additional context passed from Tier D saturation into [`solve_qcr_with_hooks`].
#[derive(Clone, Copy, Default)]
pub(crate) struct QcrExtra<'a> {
    pub(crate) forced_self: Option<&'a ForcedSelf>,
    /// When `Some`, lists `(role, pos_atoms, neg_atoms, exist_ex)` signed cubes that have
    /// pre-interned existential feedback checks.
    pub(crate) covered_overlaps: Option<&'a [SignedOverlap]>,
    /// Already-active unit `Ex` atoms in the current context (overlaps whose existential is
    /// already active do not need to be re-emitted).
    pub(crate) already_active_ex: Option<&'a super::saturate::Subs>,
    /// Full pairwise-distinctness graph over active single-successor witnesses.
    pub(crate) witness_graph: Option<&'a WitnessGraph>,
    /// Whether to run the overlap soundness & forced-disjunction check (needed when a compact
    /// minimum coexists with an explicit or intrinsic upper bound).
    pub(crate) verify_overlaps: bool,
}

fn qcr_outcome_bytes(out: &QcrOutcome) -> usize {
    match out {
        QcrOutcome::Unsat => 0,
        QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs,
            ..
        } => entailed
            .capacity()
            .saturating_mul(size_of::<usize>())
            .saturating_add(
                forced_overlap_disjs
                    .capacity()
                    .saturating_mul(size_of::<Vec<Ex>>()),
            )
            .saturating_add(
                forced_overlap_disjs
                    .iter()
                    .map(|v| v.capacity().saturating_mul(size_of::<Ex>()))
                    .sum::<usize>(),
            ),
    }
}

enum ChromaticResult {
    Exact(usize),
    LowerBound(usize),
    Stopped,
}

/// Computes the exact chromatic number (or a sound lower bound when a connected component is
/// large/hard) of the induced subgraph on `sub_nodes` (indices into `comp_adj`), decomposing
/// by connected components (`χ(G₁ ⊔ G₂) = max(χ(G₁), χ(G₂))`) and polling/admitting all
/// scratch buffers through `hooks`.
fn induced_chromatic_number(
    sub_nodes: &[usize],
    comp_adj: &[Vec<usize>],
    hooks: &mut HookTracker<'_>,
) -> ChromaticResult {
    let k_all = sub_nodes.len();
    if k_all <= 1 {
        return ChromaticResult::Exact(k_all);
    }
    // First strip isolated vertices (degree 0 inside `sub_nodes`): any non-empty graph has
    // `χ >= 1`, and isolated vertices never increase `χ` above 1.
    let outer_mark = hooks.held();
    let n_comp = comp_adj.len();
    let in_sub_bytes = n_comp.saturating_mul(size_of::<bool>());
    if !hooks.take(in_sub_bytes) {
        return ChromaticResult::Stopped;
    }
    let mut in_sub = vec![false; n_comp];
    for &u in sub_nodes {
        in_sub[u] = true;
    }
    let mut active_nodes: Vec<usize> = Vec::new();
    let mut iso_ops = 0usize;
    for (idx, &u) in sub_nodes.iter().enumerate() {
        if idx.is_multiple_of(16) && hooks.poll(1) {
            drop(active_nodes);
            drop(in_sub);
            hooks.release_to(outer_mark);
            return ChromaticResult::Stopped;
        }
        let mut has_nbr = false;
        for &v in &comp_adj[u] {
            iso_ops += 1;
            if iso_ops.is_multiple_of(32) && hooks.poll(1) {
                drop(active_nodes);
                drop(in_sub);
                hooks.release_to(outer_mark);
                return ChromaticResult::Stopped;
            }
            if v != u && in_sub[v] {
                has_nbr = true;
                break;
            }
        }
        if has_nbr {
            let Some(old_b) = admit_vec_push(&active_nodes, hooks) else {
                drop(active_nodes);
                drop(in_sub);
                hooks.release_to(outer_mark);
                return ChromaticResult::Stopped;
            };
            active_nodes.push(u);
            hooks.release(old_b);
        }
    }
    drop(in_sub);
    hooks.release(in_sub_bytes);
    if active_nodes.is_empty() {
        drop(active_nodes);
        hooks.release_to(outer_mark);
        return ChromaticResult::Exact(1);
    }
    let res = induced_chromatic_number_nonisolated(&active_nodes, comp_adj, hooks);
    drop(active_nodes);
    hooks.release_to(outer_mark);
    res
}

fn greedy_clique_lower_bound(
    k: usize,
    local_adj: &[Vec<usize>],
    order: &[usize],
    hooks: &mut HookTracker<'_>,
) -> Option<usize> {
    let mark = hooks.held();
    let clique_bytes = k.saturating_mul(size_of::<usize>());
    if !hooks.take(clique_bytes) {
        return None;
    }
    let has_edge = |a: usize, b: usize| local_adj[a].binary_search(&b).is_ok();
    let mut best_clique = 1usize;
    let mut cur_clique: Vec<usize> = Vec::with_capacity(k);
    let starts = k.min(24);
    let mut clique_ops = 0usize;
    for &start in &order[..starts] {
        if hooks.poll(1) {
            drop(cur_clique);
            hooks.release_to(mark);
            return None;
        }
        cur_clique.clear();
        cur_clique.push(start);
        for &cand in order {
            if cand == start {
                continue;
            }
            let mut fits = true;
            for &m in &cur_clique {
                clique_ops += 1;
                if clique_ops.is_multiple_of(32) && hooks.poll(1) {
                    drop(cur_clique);
                    hooks.release_to(mark);
                    return None;
                }
                if !has_edge(m, cand) {
                    fits = false;
                    break;
                }
            }
            if fits {
                cur_clique.push(cand);
            }
        }
        if cur_clique.len() > best_clique {
            best_clique = cur_clique.len();
        }
    }
    drop(cur_clique);
    hooks.release_to(mark);
    Some(best_clique)
}

fn dsatur_greedy_upper_bound(
    k: usize,
    local_adj: &[Vec<usize>],
    deg: &[usize],
    order: &[usize],
    color: &mut [usize],
    used_color: &mut [bool],
    hooks: &mut HookTracker<'_>,
) -> Option<usize> {
    color.fill(usize::MAX);
    used_color.fill(false);
    let mut greedy_ub = 0usize;
    let mut dsatur_ops = 0usize;
    for step in 0..k {
        if step.is_multiple_of(8) && hooks.poll(1) {
            return None;
        }
        let mut pick = usize::MAX;
        let mut pick_sat = 0usize;
        let mut pick_deg = 0usize;
        for &u in order {
            dsatur_ops += 1;
            if dsatur_ops.is_multiple_of(32) && hooks.poll(1) {
                return None;
            }
            if color[u] != usize::MAX {
                continue;
            }
            let mut sat = 0usize;
            for &v in &local_adj[u] {
                dsatur_ops += 1;
                if dsatur_ops.is_multiple_of(32) && hooks.poll(1) {
                    return None;
                }
                let c = color[v];
                if c != usize::MAX && !used_color[c] {
                    used_color[c] = true;
                    sat += 1;
                }
            }
            for &v in &local_adj[u] {
                dsatur_ops += 1;
                if dsatur_ops.is_multiple_of(32) && hooks.poll(1) {
                    return None;
                }
                let c = color[v];
                if c != usize::MAX {
                    used_color[c] = false;
                }
            }
            if pick == usize::MAX || sat > pick_sat || (sat == pick_sat && deg[u] > pick_deg) {
                pick = u;
                pick_sat = sat;
                pick_deg = deg[u];
            }
        }
        for &v in &local_adj[pick] {
            dsatur_ops += 1;
            if dsatur_ops.is_multiple_of(32) && hooks.poll(1) {
                return None;
            }
            let c = color[v];
            if c != usize::MAX {
                used_color[c] = true;
            }
        }
        let mut c = 0usize;
        while used_color[c] {
            dsatur_ops += 1;
            if dsatur_ops.is_multiple_of(32) && hooks.poll(1) {
                return None;
            }
            c += 1;
        }
        for &v in &local_adj[pick] {
            dsatur_ops += 1;
            if dsatur_ops.is_multiple_of(32) && hooks.poll(1) {
                return None;
            }
            let cv = color[v];
            if cv != usize::MAX {
                used_color[cv] = false;
            }
        }
        color[pick] = c;
        greedy_ub = greedy_ub.max(c + 1);
    }
    Some(greedy_ub)
}

fn induced_chromatic_number_nonisolated(
    sub_nodes: &[usize],
    comp_adj: &[Vec<usize>],
    hooks: &mut HookTracker<'_>,
) -> ChromaticResult {
    let k = sub_nodes.len();
    if k <= 1 {
        return ChromaticResult::Exact(k);
    }
    let mark = hooks.held();
    let n_comp = comp_adj.len();
    let map_bytes = n_comp.saturating_mul(size_of::<usize>());
    let adj_outer_bytes = k.saturating_mul(size_of::<Vec<usize>>());
    let deg_bytes = k.saturating_mul(size_of::<usize>());
    if !hooks.take(
        map_bytes
            .saturating_add(adj_outer_bytes)
            .saturating_add(deg_bytes),
    ) {
        return ChromaticResult::Stopped;
    }
    let mut to_local = vec![usize::MAX; n_comp];
    for (li, &u) in sub_nodes.iter().enumerate() {
        to_local[u] = li;
    }
    let mut local_adj: Vec<Vec<usize>> = Vec::with_capacity(k);
    let mut deg: Vec<usize> = vec![0; k];
    let mut adj_ops = 0usize;
    for (li, &u) in sub_nodes.iter().enumerate() {
        if li.is_multiple_of(8) && hooks.poll(1) {
            drop(local_adj);
            drop(deg);
            drop(to_local);
            hooks.release_to(mark);
            return ChromaticResult::Stopped;
        }
        let mut nbrs: Vec<usize> = Vec::new();
        for &v in &comp_adj[u] {
            adj_ops += 1;
            if adj_ops.is_multiple_of(32) && hooks.poll(1) {
                drop(nbrs);
                drop(local_adj);
                drop(deg);
                drop(to_local);
                hooks.release_to(mark);
                return ChromaticResult::Stopped;
            }
            let lv = to_local[v];
            if lv != usize::MAX && lv != li {
                let Some(old_b) = admit_vec_push(&nbrs, hooks) else {
                    drop(nbrs);
                    drop(local_adj);
                    drop(deg);
                    drop(to_local);
                    hooks.release_to(mark);
                    return ChromaticResult::Stopped;
                };
                nbrs.push(lv);
                hooks.release(old_b);
            }
        }
        nbrs.sort_unstable();
        nbrs.dedup();
        deg[li] = nbrs.len();
        local_adj.push(nbrs);
    }
    drop(to_local);
    hooks.release(map_bytes);

    // 1. Greedy clique lower bound (exact on cliques of any size, e.g. K_40).
    let work_bytes = k
        .saturating_mul(size_of::<usize>())
        .saturating_mul(3)
        .saturating_add(k.saturating_mul(size_of::<bool>()));
    if !hooks.take(work_bytes) {
        drop(local_adj);
        drop(deg);
        hooks.release_to(mark);
        return ChromaticResult::Stopped;
    }
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_unstable_by(|&a, &b| deg[b].cmp(&deg[a]).then_with(|| a.cmp(&b)));
    let Some(best_clique) = greedy_clique_lower_bound(k, &local_adj, &order, hooks) else {
        drop(order);
        drop(local_adj);
        drop(deg);
        hooks.release_to(mark);
        return ChromaticResult::Stopped;
    };

    // 2. DSATUR greedy coloring upper bound.
    let mut color = vec![usize::MAX; k];
    let mut used_color = vec![false; k];
    let Some(greedy_ub) = dsatur_greedy_upper_bound(
        k,
        &local_adj,
        &deg,
        &order,
        &mut color,
        &mut used_color,
        hooks,
    ) else {
        drop(used_color);
        drop(color);
        drop(order);
        drop(local_adj);
        drop(deg);
        hooks.release_to(mark);
        return ChromaticResult::Stopped;
    };

    if best_clique >= greedy_ub {
        drop(used_color);
        drop(color);
        drop(order);
        drop(local_adj);
        drop(deg);
        hooks.release_to(mark);
        return ChromaticResult::Exact(greedy_ub);
    }

    // 3. Exact DSATUR branch-and-bound for moderate graphs (`k <= 24`).
    if k > 24 {
        drop(used_color);
        drop(color);
        drop(order);
        drop(local_adj);
        drop(deg);
        hooks.release_to(mark);
        return ChromaticResult::LowerBound(best_clique);
    }

    struct DsaturBb<'a, 'h> {
        adj: &'a [Vec<usize>],
        deg: &'a [usize],
        order: &'a [usize],
        color: Vec<usize>,
        best_ub: usize,
        lb: usize,
        nodes_left: usize,
        hit_budget: bool,
        stopped: bool,
        hooks: &'a mut HookTracker<'h>,
    }

    impl DsaturBb<'_, '_> {
        fn dfs(&mut self, colored: usize, num_colors: usize) {
            if self.stopped || self.hit_budget || num_colors >= self.best_ub {
                return;
            }
            if colored == self.adj.len() {
                self.best_ub = num_colors;
                return;
            }
            if self.nodes_left == 0 {
                self.hit_budget = true;
                return;
            }
            self.nodes_left -= 1;
            if self.nodes_left.is_multiple_of(16) && self.hooks.poll(1) {
                self.stopped = true;
                return;
            }
            // Pick uncolored vertex with maximum saturation degree (bitmask over `<= 24` colors).
            let mut pick = usize::MAX;
            let mut pick_sat = 0u32;
            let mut pick_mask = 0u32;
            let mut pick_deg = 0usize;
            for &u in self.order {
                if self.color[u] != usize::MAX {
                    continue;
                }
                let mut mask = 0u32;
                for &v in &self.adj[u] {
                    let c = self.color[v];
                    if c != usize::MAX && c < 32 {
                        mask |= 1u32 << c;
                    }
                }
                let sat = mask.count_ones();
                if pick == usize::MAX
                    || sat > pick_sat
                    || (sat == pick_sat && self.deg[u] > pick_deg)
                {
                    pick = u;
                    pick_sat = sat;
                    pick_mask = mask;
                    pick_deg = self.deg[u];
                }
            }
            let max_c = num_colors.min(self.best_ub - 1);
            for c in 0..=max_c {
                if c >= self.best_ub {
                    break;
                }
                if (pick_mask >> c) & 1 != 0 {
                    continue;
                }
                self.color[pick] = c;
                let next_colors = num_colors.max(c + 1);
                if next_colors < self.best_ub {
                    self.dfs(colored + 1, next_colors);
                }
                self.color[pick] = usize::MAX;
                if self.stopped || self.hit_budget || self.best_ub <= self.lb {
                    return;
                }
            }
        }
    }

    color.fill(usize::MAX);
    drop(used_color);
    let mut bb = DsaturBb {
        adj: &local_adj,
        deg: &deg,
        order: &order,
        color,
        best_ub: greedy_ub,
        lb: best_clique,
        nodes_left: 4096,
        hit_budget: false,
        stopped: false,
        hooks,
    };
    bb.dfs(0, 0);
    let res = if bb.stopped {
        ChromaticResult::Stopped
    } else if bb.hit_budget && bb.best_ub > bb.lb {
        ChromaticResult::LowerBound(bb.lb)
    } else {
        ChromaticResult::Exact(bb.best_ub)
    };
    drop(bb);
    drop(order);
    drop(local_adj);
    drop(deg);
    hooks.release_to(mark);
    res
}

enum ColoringVerify {
    Verified,
    Unverified,
    Stopped,
}

/// Verifies whether a connected component of `WitnessGraph` admits a proper list-coloring
/// into the integer slot capacities `sat_witness[v]` (breaking symmetry across identical
/// unused slots inside each region `v`).
fn verify_witness_list_coloring(
    comp_adj: &[Vec<usize>],
    node_vars: &[Vec<usize>],
    sat_witness: &[u128],
    hooks: &mut HookTracker<'_>,
) -> ColoringVerify {
    let k = comp_adj.len();
    if k <= 1 {
        return ColoringVerify::Verified;
    }
    let mark = hooks.held();
    let nvars = sat_witness.len();
    let scratch_bytes = nvars
        .saturating_mul(size_of::<usize>())
        .saturating_mul(2)
        .saturating_add(k.saturating_mul(size_of::<Option<(usize, usize)>>()));
    if !hooks.take(scratch_bytes) {
        return ColoringVerify::Stopped;
    }
    let mut cap: Vec<usize> = Vec::with_capacity(nvars);
    for &w in sat_witness {
        cap.push(w.min(k as u128) as usize);
    }
    let mut used_in_region = vec![0usize; nvars];
    let mut assigned: Vec<Option<(usize, usize)>> = vec![None; k];

    // 1. Fast greedy MRV + DSATUR list-coloring (works for any component size `k`).
    let mut greedy_ok = true;
    let mut lc_ops = 0usize;
    for step in 0..k {
        if step.is_multiple_of(8) && hooks.poll(1) {
            drop(assigned);
            drop(used_in_region);
            drop(cap);
            hooks.release_to(mark);
            return ColoringVerify::Stopped;
        }
        let mut pick = usize::MAX;
        let mut pick_avail = usize::MAX;
        let mut pick_deg = 0usize;
        for u in 0..k {
            lc_ops += 1;
            if lc_ops.is_multiple_of(32) && hooks.poll(1) {
                drop(assigned);
                drop(used_in_region);
                drop(cap);
                hooks.release_to(mark);
                return ColoringVerify::Stopped;
            }
            if assigned[u].is_some() {
                continue;
            }
            let mut avail = 0usize;
            for &v in &node_vars[u] {
                lc_ops += 1;
                if lc_ops.is_multiple_of(32) && hooks.poll(1) {
                    drop(assigned);
                    drop(used_in_region);
                    drop(cap);
                    hooks.release_to(mark);
                    return ColoringVerify::Stopped;
                }
                if cap[v] == 0 {
                    continue;
                }
                let mut blocked = 0usize;
                for &w in &comp_adj[u] {
                    lc_ops += 1;
                    if lc_ops.is_multiple_of(32) && hooks.poll(1) {
                        drop(assigned);
                        drop(used_in_region);
                        drop(cap);
                        hooks.release_to(mark);
                        return ColoringVerify::Stopped;
                    }
                    if let Some((wv, _)) = assigned[w]
                        && wv == v
                    {
                        blocked += 1;
                    }
                }
                avail = avail.saturating_add(cap[v].saturating_sub(blocked));
            }
            let d = comp_adj[u].len();
            if pick == usize::MAX || avail < pick_avail || (avail == pick_avail && d > pick_deg) {
                pick = u;
                pick_avail = avail;
                pick_deg = d;
            }
        }
        let mut chosen: Option<(usize, usize, bool)> = None;
        // Prefer reusing an already-opened non-conflicting slot to conserve slots, else open
        // a fresh slot in the allowed region with the largest remaining unused capacity.
        for &v in &node_vars[pick] {
            lc_ops += 1;
            if lc_ops.is_multiple_of(32) && hooks.poll(1) {
                drop(assigned);
                drop(used_in_region);
                drop(cap);
                hooks.release_to(mark);
                return ColoringVerify::Stopped;
            }
            for s in 0..used_in_region[v] {
                lc_ops += 1;
                if lc_ops.is_multiple_of(32) && hooks.poll(1) {
                    drop(assigned);
                    drop(used_in_region);
                    drop(cap);
                    hooks.release_to(mark);
                    return ColoringVerify::Stopped;
                }
                let mut conflict = false;
                for &w in &comp_adj[pick] {
                    lc_ops += 1;
                    if lc_ops.is_multiple_of(32) && hooks.poll(1) {
                        drop(assigned);
                        drop(used_in_region);
                        drop(cap);
                        hooks.release_to(mark);
                        return ColoringVerify::Stopped;
                    }
                    if assigned[w] == Some((v, s)) {
                        conflict = true;
                        break;
                    }
                }
                if !conflict {
                    chosen = Some((v, s, false));
                    break;
                }
            }
            if chosen.is_some() {
                break;
            }
        }
        if chosen.is_none() {
            let mut best_v = usize::MAX;
            let mut best_rem = 0usize;
            for &v in &node_vars[pick] {
                lc_ops += 1;
                if lc_ops.is_multiple_of(32) && hooks.poll(1) {
                    drop(assigned);
                    drop(used_in_region);
                    drop(cap);
                    hooks.release_to(mark);
                    return ColoringVerify::Stopped;
                }
                let rem = cap[v].saturating_sub(used_in_region[v]);
                if rem > best_rem {
                    best_rem = rem;
                    best_v = v;
                }
            }
            if best_v != usize::MAX {
                chosen = Some((best_v, used_in_region[best_v], true));
            }
        }
        if let Some((v, s, is_fresh)) = chosen {
            assigned[pick] = Some((v, s));
            if is_fresh {
                used_in_region[v] += 1;
            }
        } else {
            greedy_ok = false;
            break;
        }
    }

    if greedy_ok {
        drop(assigned);
        drop(used_in_region);
        drop(cap);
        hooks.release_to(mark);
        return ColoringVerify::Verified;
    }

    // 2. Bounded exact backtracking list-coloring with slot-symmetry breaking (`k <= 20`).
    if k > 20 {
        drop(assigned);
        drop(used_in_region);
        drop(cap);
        hooks.release_to(mark);
        return ColoringVerify::Unverified;
    }

    assigned.fill(None);
    used_in_region.fill(0);

    struct ListColorBb<'a, 'h> {
        adj: &'a [Vec<usize>],
        node_vars: &'a [Vec<usize>],
        cap: &'a [usize],
        used_in_region: Vec<usize>,
        assigned: Vec<Option<(usize, usize)>>,
        nodes_left: usize,
        inner_ops: usize,
        stopped: bool,
        hooks: &'a mut HookTracker<'h>,
    }

    impl ListColorBb<'_, '_> {
        #[inline]
        fn tick(&mut self) -> bool {
            self.inner_ops += 1;
            if self.inner_ops.is_multiple_of(32) && self.hooks.poll(1) {
                self.stopped = true;
                return false;
            }
            true
        }

        fn dfs(&mut self, placed: usize) -> bool {
            if self.stopped {
                return false;
            }
            if placed == self.adj.len() {
                return true;
            }
            if self.nodes_left == 0 {
                return false;
            }
            self.nodes_left -= 1;
            if self.nodes_left.is_multiple_of(16) && self.hooks.poll(1) {
                self.stopped = true;
                return false;
            }
            let mut pick = usize::MAX;
            let mut pick_choices = usize::MAX;
            let mut pick_deg = 0usize;
            for u in 0..self.adj.len() {
                if self.assigned[u].is_some() {
                    continue;
                }
                let mut choices = 0usize;
                for &v in &self.node_vars[u] {
                    if !self.tick() {
                        return false;
                    }
                    if self.cap[v] == 0 {
                        continue;
                    }
                    let u_reg = self.used_in_region[v];
                    for s in 0..u_reg {
                        let mut conflict = false;
                        for &w in &self.adj[u] {
                            if !self.tick() {
                                return false;
                            }
                            if self.assigned[w] == Some((v, s)) {
                                conflict = true;
                                break;
                            }
                        }
                        if !conflict {
                            choices += 1;
                        }
                    }
                    if u_reg < self.cap[v] {
                        choices += 1;
                    }
                }
                if choices == 0 {
                    return false;
                }
                let d = self.adj[u].len();
                if pick == usize::MAX
                    || choices < pick_choices
                    || (choices == pick_choices && d > pick_deg)
                {
                    pick = u;
                    pick_choices = choices;
                    pick_deg = d;
                }
            }
            for &v in &self.node_vars[pick] {
                if !self.tick() {
                    return false;
                }
                if self.cap[v] == 0 {
                    continue;
                }
                let u_reg = self.used_in_region[v];
                for s in 0..u_reg {
                    let mut conflict = false;
                    for &w in &self.adj[pick] {
                        if !self.tick() {
                            return false;
                        }
                        if self.assigned[w] == Some((v, s)) {
                            conflict = true;
                            break;
                        }
                    }
                    if !conflict {
                        self.assigned[pick] = Some((v, s));
                        if self.dfs(placed + 1) {
                            return true;
                        }
                        self.assigned[pick] = None;
                        if self.stopped || self.nodes_left == 0 {
                            return false;
                        }
                    }
                }
                if u_reg < self.cap[v] {
                    self.assigned[pick] = Some((v, u_reg));
                    self.used_in_region[v] = u_reg + 1;
                    if self.dfs(placed + 1) {
                        return true;
                    }
                    self.used_in_region[v] = u_reg;
                    self.assigned[pick] = None;
                    if self.stopped || self.nodes_left == 0 {
                        return false;
                    }
                }
            }
            false
        }
    }

    let mut bb = ListColorBb {
        adj: comp_adj,
        node_vars,
        cap: &cap,
        used_in_region,
        assigned,
        nodes_left: 4096,
        inner_ops: 0,
        stopped: false,
        hooks,
    };
    let ok = bb.dfs(0);
    let res = if bb.stopped {
        ColoringVerify::Stopped
    } else if ok {
        ColoringVerify::Verified
    } else {
        ColoringVerify::Unverified
    };
    drop(bb);
    drop(cap);
    hooks.release_to(mark);
    res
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

/// Returns `Some(true)` if superrole closures `sa` and `sb` hit two distinct positions of
/// group `g` (two different members, or one repeated member present in both `sa` and `sb`),
/// polling `poll` over traversed entries and returning `None` on stop/cancellation.
fn group_disjoint_hit(
    sa: &[Role],
    sb: &[Role],
    g: &[(Role, bool)],
    walk_ops: &mut usize,
    mut poll: impl FnMut(usize) -> bool,
) -> Option<bool> {
    let mut a_first: Option<(Role, bool)> = None;
    let mut a_second = false;
    let mut b_first: Option<Role> = None;
    let mut b_second = false;
    if g.len() <= (sa.len() + sb.len()).saturating_mul(4) {
        for &(m, rep) in g {
            *walk_ops += 1;
            if (*walk_ops).is_multiple_of(32) && !poll(1) {
                return None;
            }
            let in_a = sa.binary_search(&m).is_ok();
            let in_b = sb.binary_search(&m).is_ok();
            if in_a {
                if a_first.is_none() {
                    a_first = Some((m, rep));
                } else {
                    a_second = true;
                }
            }
            if in_b {
                if b_first.is_none() {
                    b_first = Some(m);
                } else {
                    b_second = true;
                }
            }
            if in_a && in_b && rep {
                return Some(true);
            }
            if let (Some((af, _)), Some(bf)) = (a_first, b_first)
                && (af != bf || a_second || b_second)
            {
                return Some(true);
            }
        }
    } else {
        for &s in sa {
            *walk_ops += 1;
            if (*walk_ops).is_multiple_of(32) && !poll(1) {
                return None;
            }
            if let Ok(idx) = g.binary_search_by_key(&s, |&(r, _)| r) {
                let (_, rep) = g[idx];
                if a_first.is_none() {
                    a_first = Some((s, rep));
                } else {
                    a_second = true;
                }
                if rep && sb.binary_search(&s).is_ok() {
                    return Some(true);
                }
                if a_second {
                    break;
                }
            }
        }
        let Some((af, af_rep)) = a_first else {
            return Some(false);
        };
        for &s in sb {
            *walk_ops += 1;
            if (*walk_ops).is_multiple_of(32) && !poll(1) {
                return None;
            }
            if g.binary_search_by_key(&s, |&(r, _)| r).is_ok() && (s != af || a_second || af_rep) {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// Returns `Some(true)` if any group in `bg.role_disjoint` has two distinct positions hit by
/// `sa` and `sb` (including `sa == sb` for self-disjoint roles), polling `hooks` and
/// returning `None` if stopped.
fn supers_disjoint_polled(
    sa: &[Role],
    sb: &[Role],
    bg: &QcrBackground,
    walk_ops: &mut usize,
    hooks: &mut HookTracker<'_>,
) -> Option<bool> {
    for g in &bg.role_disjoint {
        *walk_ops += 1;
        if (*walk_ops).is_multiple_of(32) && hooks.poll(1) {
            return None;
        }
        if group_disjoint_hit(sa, sb, g, walk_ops, |u| !hooks.poll(u))? {
            return Some(true);
        }
    }
    Some(false)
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
#[allow(dead_code)]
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

/// Like [`solve_qcr_with_hooks`], but retains the admitted heap byte credit of the
/// returned [`QcrOutcome`] on `hooks` and returns `(outcome, retained_bytes)` so an outer
/// guard holds continuous live coverage across the return boundary until the caller drops
/// the returned vectors.
pub(crate) fn solve_qcr_with_retained_hooks(
    constraints: &[CardConstraint],
    queries: &[CardQuery],
    bg: &QcrBackground,
    budget: SolveBudget,
    extra: QcrExtra<'_>,
    hooks: &mut dyn SolveHooks,
) -> (QcrOutcome, usize) {
    let mut tracker = HookTracker::new(hooks);
    let out = solve_qcr_tracked(constraints, queries, bg, budget, extra, &mut tracker);
    let retained = tracker.into_held();
    (out, retained)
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

    let has_witness_graph = extra.witness_graph.is_some_and(|wg| !wg.is_empty());
    if constraints.is_empty() && extra.forced_self.is_none() && !has_witness_graph {
        // Without active constraints, check only trivial queries (e.g., `≥ 0`, `≤ m r.⊥`).
        let mut entailed = Vec::new();
        for (qi, q) in queries.iter().enumerate() {
            let triv = matches!(
                q,
                CardQuery::AtLeast { n: 0, .. }
                    | CardQuery::AtMost {
                        filler: FillerExpr::Bot,
                        ..
                    }
                    | CardQuery::Exact {
                        filler: FillerExpr::Bot,
                        n: 0,
                        ..
                    }
            );
            if triv {
                let Some(old_b) = admit_vec_push(&entailed, hooks) else {
                    drop(entailed);
                    hooks.release_to(entry_mark);
                    return empty_sat(Some(QcrIncomplete::Stopped));
                };
                entailed.push(qi);
                hooks.release(old_b);
            }
        }
        return QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs: Vec::new(),
            incomplete: base_incomplete,
        };
    }

    // Collect all roles present in active constraints, forced self-neighbor, and witness graph.
    let wg_roles_len = extra.witness_graph.map_or(0, |wg| wg.witnesses.len());
    let role_cap = constraints
        .len()
        .saturating_add(extra.forced_self.map_or(0, |s| s.roles.len()))
        .saturating_add(wg_roles_len);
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
    if let Some(wg) = extra.witness_graph {
        for (r, _) in &wg.witnesses {
            active_roles.push(*r);
        }
    }
    active_roles.sort_unstable();
    active_roles.dedup();

    // Precompute closed superroles for every active role (and query role).
    let cache_cap = active_roles.len().saturating_add(queries.len());
    if !hooks.take(hash_table_bytes(cache_cap, size_of::<(Role, Vec<Role>)>())) {
        drop(active_roles);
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
            drop(role_supers_cache);
            drop(active_roles);
            hooks.release_to(entry_mark);
            return empty_sat(Some(QcrIncomplete::Stopped));
        }
        let sups = closed_role_supers(r, bg);
        let actual = sups.capacity().saturating_mul(size_of::<Role>());
        if actual > est {
            if !hooks.take(actual - est) {
                drop(sups);
                drop(role_supers_cache);
                drop(active_roles);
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
                drop(role_supers_cache);
                drop(active_roles);
                hooks.release_to(entry_mark);
                return empty_sat(Some(QcrIncomplete::Stopped));
            }
            let sups = closed_role_supers(qr, bg);
            let actual = sups.capacity().saturating_mul(size_of::<Role>());
            if actual > est {
                if !hooks.take(actual - est) {
                    drop(sups);
                    drop(role_supers_cache);
                    drop(active_roles);
                    hooks.release_to(entry_mark);
                    return empty_sat(Some(QcrIncomplete::Stopped));
                }
            } else if est > actual {
                hooks.release(est - actual);
            }
            e.insert(sups);
        }
    }

    let related =
        |a: Role, b: Role, walk_ops: &mut usize, hooks: &mut HookTracker<'_>| -> Option<bool> {
            if a == b {
                return Some(true);
            }
            let sa = role_supers_cache[&a].as_slice();
            let sb = role_supers_cache[&b].as_slice();
            if sa.binary_search(&b).is_ok() || sb.binary_search(&a).is_ok() {
                return Some(true);
            }
            // Two roles sharing a common superrole or inheriting mutually disjoint superroles interact.
            for &s in sa {
                *walk_ops += 1;
                if (*walk_ops).is_multiple_of(32) && hooks.poll(1) {
                    return None;
                }
                if sb.binary_search(&s).is_ok() {
                    return Some(true);
                }
            }
            if supers_disjoint_polled(sa, sb, bg, walk_ops, hooks)? {
                return Some(true);
            }
            if let Some(wg) = extra.witness_graph {
                for &(i, j) in &wg.edges {
                    *walk_ops += 1;
                    if (*walk_ops).is_multiple_of(32) && hooks.poll(1) {
                        return None;
                    }
                    let ri = wg.witnesses[i].0;
                    let rj = wg.witnesses[j].0;
                    if (ri == a && rj == b) || (ri == b && rj == a) {
                        return Some(true);
                    }
                }
            }
            Some(false)
        };

    // Build connected components over active roles linked by subrole, inherited disjointness,
    // simultaneous presence in `forced_self`, or witness-graph edges. Pre-allocate reused
    // `stack`, `members_buf`, and sorted `self_roles_sorted` at exact capacities so no vector
    // doubles and forced-self membership checks stay O(log |self_roles|) instead of linear.
    let n_active = active_roles.len();
    let self_roles_slice = extra.forced_self.map_or(&[][..], |fs| fs.roles.as_slice());
    let self_roles_bytes = self_roles_slice.len().saturating_mul(size_of::<Role>());
    let scratch_role_vecs = n_active
        .saturating_mul(size_of::<Role>())
        .saturating_mul(2)
        .saturating_add(self_roles_bytes);
    let comp_meta_bytes = hash_table_bytes(n_active, size_of::<(Role, usize)>())
        .saturating_add(n_active.saturating_mul(size_of::<Vec<Role>>()))
        .saturating_add(n_active.saturating_mul(size_of::<Role>()))
        .saturating_add(scratch_role_vecs);
    if !hooks.take(comp_meta_bytes) {
        drop(role_supers_cache);
        drop(active_roles);
        hooks.release_to(entry_mark);
        return empty_sat(Some(QcrIncomplete::Stopped));
    }
    let mut role_to_comp: FxHashMap<Role, usize> =
        FxHashMap::with_capacity_and_hasher(n_active, Default::default());
    let mut comp_roles: Vec<Vec<Role>> = Vec::with_capacity(n_active);
    let mut stack: Vec<Role> = Vec::with_capacity(n_active);
    let mut members_buf: Vec<Role> = Vec::with_capacity(n_active);
    let mut self_roles_sorted: Vec<Role> = Vec::with_capacity(self_roles_slice.len());
    let mut walk_ops = 0usize;
    for &sr in self_roles_slice {
        walk_ops += 1;
        if walk_ops.is_multiple_of(32) && hooks.poll(1) {
            drop(self_roles_sorted);
            drop(members_buf);
            drop(stack);
            drop(comp_roles);
            drop(role_to_comp);
            drop(role_supers_cache);
            drop(active_roles);
            hooks.release_to(entry_mark);
            return empty_sat(Some(QcrIncomplete::Stopped));
        }
        self_roles_sorted.push(sr);
    }
    self_roles_sorted.sort_unstable();
    self_roles_sorted.dedup();

    for &r in &active_roles {
        if role_to_comp.contains_key(&r) {
            continue;
        }
        let cid = comp_roles.len();
        stack.clear();
        members_buf.clear();
        stack.push(r);
        role_to_comp.insert(r, cid);
        while let Some(u) = stack.pop() {
            if hooks.poll(1) {
                drop(self_roles_sorted);
                drop(members_buf);
                drop(stack);
                drop(comp_roles);
                drop(role_to_comp);
                drop(role_supers_cache);
                drop(active_roles);
                hooks.release_to(entry_mark);
                return empty_sat(Some(QcrIncomplete::Stopped));
            }
            members_buf.push(u);
            let u_in_self = self_roles_sorted.binary_search(&u).is_ok();
            for &v in &active_roles {
                walk_ops += 1;
                if walk_ops.is_multiple_of(32) && hooks.poll(1) {
                    drop(self_roles_sorted);
                    drop(members_buf);
                    drop(stack);
                    drop(comp_roles);
                    drop(role_to_comp);
                    drop(role_supers_cache);
                    drop(active_roles);
                    hooks.release_to(entry_mark);
                    return empty_sat(Some(QcrIncomplete::Stopped));
                }
                if role_to_comp.contains_key(&v) {
                    continue;
                }
                let is_rel = if u_in_self && self_roles_sorted.binary_search(&v).is_ok() {
                    true
                } else {
                    let Some(rel) = related(u, v, &mut walk_ops, hooks) else {
                        drop(self_roles_sorted);
                        drop(members_buf);
                        drop(stack);
                        drop(comp_roles);
                        drop(role_to_comp);
                        drop(role_supers_cache);
                        drop(active_roles);
                        hooks.release_to(entry_mark);
                        return empty_sat(Some(QcrIncomplete::Stopped));
                    };
                    rel
                };
                if is_rel {
                    role_to_comp.insert(v, cid);
                    stack.push(v);
                }
            }
        }
        members_buf.sort_unstable();
        let mut members = Vec::with_capacity(members_buf.len());
        members.extend_from_slice(&members_buf);
        comp_roles.push(members);
    }
    drop(self_roles_sorted);
    drop(members_buf);
    drop(stack);
    hooks.release(scratch_role_vecs);

    // Pre-count exact premise and query counts per component before allocating any group
    // vector so `Vec::with_capacity(exact_count)` never doubles or overlaps on resize.
    let ncomp = comp_roles.len();
    let count_bytes = ncomp
        .saturating_mul(size_of::<usize>())
        .saturating_mul(2)
        .saturating_add(queries.len().saturating_mul(size_of::<usize>()));
    if !hooks.take(count_bytes) {
        drop(comp_roles);
        drop(role_to_comp);
        drop(role_supers_cache);
        drop(active_roles);
        hooks.release_to(entry_mark);
        return empty_sat(Some(QcrIncomplete::Stopped));
    }
    let mut cons_counts: Vec<usize> = vec![0; ncomp];
    for (ci, c) in constraints.iter().enumerate() {
        if ci > 0 && ci.is_multiple_of(64) && hooks.poll(1) {
            drop(cons_counts);
            drop(comp_roles);
            drop(role_to_comp);
            drop(role_supers_cache);
            drop(active_roles);
            hooks.release_to(entry_mark);
            return empty_sat(Some(QcrIncomplete::Stopped));
        }
        let cid = role_to_comp[&c.role];
        cons_counts[cid] += 1;
    }
    let mut query_counts: Vec<usize> = vec![0; ncomp];
    let mut query_target: Vec<usize> = vec![usize::MAX; queries.len()];
    let mut unmatched_count = 0usize;
    for (qi, q) in queries.iter().enumerate() {
        if qi > 0 && qi.is_multiple_of(64) && hooks.poll(1) {
            drop(query_target);
            drop(query_counts);
            drop(cons_counts);
            drop(comp_roles);
            drop(role_to_comp);
            drop(role_supers_cache);
            drop(active_roles);
            hooks.release_to(entry_mark);
            return empty_sat(Some(QcrIncomplete::Stopped));
        }
        let qr = q.role();
        if let Some(&cid) = role_to_comp.get(&qr) {
            query_target[qi] = cid;
            query_counts[cid] += 1;
        } else {
            let mut matched_cid: Option<usize> = None;
            for (cid, members) in comp_roles.iter().enumerate() {
                for &m in members {
                    let Some(rel) = related(m, qr, &mut walk_ops, hooks) else {
                        drop(query_target);
                        drop(query_counts);
                        drop(cons_counts);
                        drop(comp_roles);
                        drop(role_to_comp);
                        drop(role_supers_cache);
                        drop(active_roles);
                        hooks.release_to(entry_mark);
                        return empty_sat(Some(QcrIncomplete::Stopped));
                    };
                    if rel {
                        matched_cid = Some(cid);
                        break;
                    }
                }
                if matched_cid.is_some() {
                    break;
                }
            }
            if let Some(cid) = matched_cid {
                query_target[qi] = cid;
                query_counts[cid] += 1;
            } else {
                unmatched_count += 1;
            }
        }
    }

    let matched_query_count = queries.len().saturating_sub(unmatched_count);
    let unmatched_bytes = unmatched_count.saturating_mul(size_of::<usize>());
    let group_bytes = ncomp
        .saturating_mul(
            size_of::<Vec<&CardConstraint>>().saturating_add(size_of::<Vec<(usize, &CardQuery)>>()),
        )
        .saturating_add(
            constraints
                .len()
                .saturating_mul(size_of::<&CardConstraint>()),
        )
        .saturating_add(matched_query_count.saturating_mul(size_of::<(usize, &CardQuery)>()))
        .saturating_add(unmatched_bytes);
    if !hooks.take(group_bytes) {
        drop(query_target);
        drop(query_counts);
        drop(cons_counts);
        drop(comp_roles);
        drop(role_to_comp);
        drop(role_supers_cache);
        drop(active_roles);
        hooks.release_to(entry_mark);
        return empty_sat(Some(QcrIncomplete::Stopped));
    }
    let mut comp_cons: Vec<Vec<&CardConstraint>> = Vec::with_capacity(ncomp);
    for &cnt in &cons_counts {
        comp_cons.push(Vec::with_capacity(cnt));
    }
    for c in constraints {
        let cid = role_to_comp[&c.role];
        comp_cons[cid].push(c);
    }
    let self_cid = extra
        .forced_self
        .and_then(|fs| fs.roles.first().and_then(|r| role_to_comp.get(r).copied()));

    let mut comp_queries: Vec<Vec<(usize, &CardQuery)>> = Vec::with_capacity(ncomp);
    for &cnt in &query_counts {
        comp_queries.push(Vec::with_capacity(cnt));
    }
    let mut unmatched_queries: Vec<usize> = Vec::with_capacity(unmatched_count);
    for (qi, q) in queries.iter().enumerate() {
        let cid = query_target[qi];
        if cid != usize::MAX {
            comp_queries[cid].push((qi, q));
        } else {
            unmatched_queries.push(qi);
        }
    }
    drop(query_target);
    drop(query_counts);
    drop(cons_counts);
    hooks.release(count_bytes);

    let mut all_entailed: Vec<usize> = Vec::new();
    let mut all_forced_overlaps: Vec<Vec<Ex>> = Vec::new();
    for qi in unmatched_queries {
        let triv = matches!(
            &queries[qi],
            CardQuery::AtLeast { n: 0, .. }
                | CardQuery::AtMost {
                    filler: FillerExpr::Bot,
                    ..
                }
                | CardQuery::Exact {
                    filler: FillerExpr::Bot,
                    n: 0,
                    ..
                }
        );
        if triv {
            let Some(old_b) = admit_vec_push(&all_entailed, hooks) else {
                drop(all_forced_overlaps);
                drop(all_entailed);
                drop(comp_queries);
                drop(comp_cons);
                drop(comp_roles);
                drop(role_to_comp);
                drop(role_supers_cache);
                drop(active_roles);
                hooks.release_to(entry_mark);
                return empty_sat(Some(QcrIncomplete::Stopped));
            };
            all_entailed.push(qi);
            hooks.release(old_b);
        }
    }
    hooks.release(unmatched_bytes);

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
            witness_graph: extra.witness_graph,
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
                drop(all_forced_overlaps);
                drop(all_entailed);
                drop(comp_queries);
                drop(comp_cons);
                drop(comp_roles);
                drop(role_to_comp);
                drop(role_supers_cache);
                drop(active_roles);
                hooks.release_to(entry_mark);
                return QcrOutcome::Unsat;
            }
            QcrOutcome::Sat {
                entailed,
                forced_overlap_disjs,
                incomplete,
            } => {
                // `entailed` and `forced_overlap_disjs` arrived with their capacity bytes
                // retained on `hooks`. Admit any growth of `all_entailed` / `all_forced_overlaps`
                // BEFORE extending, then drop consumed outer shells and release them.
                let ent_shell = entailed.capacity().saturating_mul(size_of::<usize>());
                let disj_shell = forced_overlap_disjs
                    .capacity()
                    .saturating_mul(size_of::<Vec<Ex>>());
                if !entailed.is_empty() {
                    let Some(old_b) = admit_vec_reserve(&all_entailed, entailed.len(), hooks)
                    else {
                        drop(entailed);
                        drop(forced_overlap_disjs);
                        drop(all_forced_overlaps);
                        drop(all_entailed);
                        drop(comp_queries);
                        drop(comp_cons);
                        drop(comp_roles);
                        drop(role_to_comp);
                        drop(role_supers_cache);
                        drop(active_roles);
                        hooks.release_to(entry_mark);
                        return empty_sat(Some(QcrIncomplete::Stopped));
                    };
                    all_entailed.extend(entailed);
                    hooks.release(old_b.saturating_add(ent_shell));
                } else {
                    drop(entailed);
                    hooks.release(ent_shell);
                }
                if !forced_overlap_disjs.is_empty() {
                    let Some(old_b) =
                        admit_vec_reserve(&all_forced_overlaps, forced_overlap_disjs.len(), hooks)
                    else {
                        drop(forced_overlap_disjs);
                        drop(all_forced_overlaps);
                        drop(all_entailed);
                        drop(comp_queries);
                        drop(comp_cons);
                        drop(comp_roles);
                        drop(role_to_comp);
                        drop(role_supers_cache);
                        drop(active_roles);
                        hooks.release_to(entry_mark);
                        return empty_sat(Some(QcrIncomplete::Stopped));
                    };
                    all_forced_overlaps.extend(forced_overlap_disjs);
                    hooks.release(old_b.saturating_add(disj_shell));
                } else {
                    drop(forced_overlap_disjs);
                    hooks.release(disj_shell);
                }
                overall_incomplete = QcrIncomplete::merge(overall_incomplete, incomplete);
                if overall_incomplete == Some(QcrIncomplete::Stopped) {
                    break;
                }
            }
        }
    }

    all_entailed.sort_unstable();
    all_entailed.dedup();
    all_forced_overlaps.sort_unstable();
    all_forced_overlaps.dedup();
    let out = QcrOutcome::Sat {
        entailed: all_entailed,
        forced_overlap_disjs: all_forced_overlaps,
        incomplete: overall_incomplete,
    };
    let out_bytes = qcr_outcome_bytes(&out);
    drop(comp_queries);
    drop(comp_cons);
    drop(comp_roles);
    drop(role_to_comp);
    drop(role_supers_cache);
    drop(active_roles);
    hooks.release_to(entry_mark.saturating_add(out_bytes));
    out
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
    // (including `i == j` when a single role inherits two mutually disjoint superroles or a
    // repeated group member, and off-component disjoint superroles).
    let mut local_rdis: Vec<(usize, usize)> = Vec::new();
    let mut walk_ops = 0usize;
    for i in 0..nr {
        for j in i..nr {
            let Some(disj) =
                supers_disjoint_polled(&full_supers[i], &full_supers[j], bg, &mut walk_ops, hooks)
            else {
                return RoleMaskBuild::Stopped;
            };
            if disj {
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
                let Some(old_b) = admit_vec_push(&comp_ranges, hooks) else {
                    return RoleMaskBuild::Stopped;
                };
                comp_ranges.push((ri, range_idx));
                hooks.release(old_b);
            }
        }
    }

    RoleMaskBuild::Ok {
        role_idx,
        role_masks,
        comp_ranges,
    }
}

enum LocalAtomsBuild {
    Ok(Vec<u32>),
    Budget,
    Stopped,
}

/// Collects sorted deduplicated concept atoms appearing in `cons`, `forced_self`,
/// `witness_graph`, `comp_ranges`, and optional `queries`, pre-admitting every unique
/// atom insertion through `hooks` so duplicate premises never allocate `O(cons.len())`.
#[allow(clippy::too_many_arguments)]
fn collect_local_atoms_admitted(
    roles: &[Role],
    cons: &[&CardConstraint],
    forced_self: Option<&ForcedSelf>,
    witness_graph: Option<&WitnessGraph>,
    comp_ranges: &[(usize, usize)],
    queries: &[(usize, &CardQuery)],
    bg: &QcrBackground,
    max_atoms: usize,
    hooks: &mut HookTracker<'_>,
) -> LocalAtomsBuild {
    let mark = hooks.held();
    let mut atoms: Vec<u32> = Vec::new();
    let mut ops = 0usize;
    let mut feed = |expr: &FillerExpr, atoms: &mut Vec<u32>, hooks: &mut HookTracker<'_>| {
        ops += 1;
        if ops.is_multiple_of(64) && hooks.poll(1) {
            return Err(());
        }
        expr.collect_atoms_unique_admitted(atoms, Some(max_atoms), hooks)
    };
    for c in cons {
        match feed(&c.filler, &mut atoms, hooks) {
            Ok(true) => {}
            Ok(false) => {
                drop(atoms);
                hooks.release_to(mark);
                return LocalAtomsBuild::Budget;
            }
            Err(()) => {
                drop(atoms);
                hooks.release_to(mark);
                return LocalAtomsBuild::Stopped;
            }
        }
    }
    if let Some(fs) = forced_self {
        match feed(&fs.filler, &mut atoms, hooks) {
            Ok(true) => {}
            Ok(false) => {
                drop(atoms);
                hooks.release_to(mark);
                return LocalAtomsBuild::Budget;
            }
            Err(()) => {
                drop(atoms);
                hooks.release_to(mark);
                return LocalAtomsBuild::Stopped;
            }
        }
    }
    if let Some(wg) = witness_graph {
        for (r, f) in &wg.witnesses {
            if roles.binary_search(r).is_ok() {
                match feed(f, &mut atoms, hooks) {
                    Ok(true) => {}
                    Ok(false) => {
                        drop(atoms);
                        hooks.release_to(mark);
                        return LocalAtomsBuild::Budget;
                    }
                    Err(()) => {
                        drop(atoms);
                        hooks.release_to(mark);
                        return LocalAtomsBuild::Stopped;
                    }
                }
            }
        }
    }
    for &(_, ridx) in comp_ranges {
        match feed(&bg.role_ranges[ridx].1, &mut atoms, hooks) {
            Ok(true) => {}
            Ok(false) => {
                drop(atoms);
                hooks.release_to(mark);
                return LocalAtomsBuild::Budget;
            }
            Err(()) => {
                drop(atoms);
                hooks.release_to(mark);
                return LocalAtomsBuild::Stopped;
            }
        }
    }
    for &(_, q) in queries {
        match feed(q.filler(), &mut atoms, hooks) {
            Ok(true) => {}
            Ok(false) => {
                drop(atoms);
                hooks.release_to(mark);
                return LocalAtomsBuild::Budget;
            }
            Err(()) => {
                drop(atoms);
                hooks.release_to(mark);
                return LocalAtomsBuild::Stopped;
            }
        }
    }
    LocalAtomsBuild::Ok(atoms)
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

    // Fast path: if there are no queries, just solve core directly.
    if queries.is_empty() {
        let out = solve_role_set(core_roles, cons, &[], bg, budget, extra, hooks);
        let out_bytes = qcr_outcome_bytes(&out);
        hooks.release_to(entry_mark.saturating_add(out_bytes));
        return out;
    }

    // Build combined role list (core roles + any extra roles only mentioned in queries).
    let roles_cap = core_roles.len().saturating_add(queries.len());
    if !hooks.take(roles_cap.saturating_mul(size_of::<Role>())) {
        return QcrOutcome::Sat {
            entailed: Vec::new(),
            forced_overlap_disjs: Vec::new(),
            incomplete: Some(QcrIncomplete::Stopped),
        };
    }
    let mut all_roles = Vec::with_capacity(roles_cap);
    all_roles.extend_from_slice(core_roles);
    let mut queries_add_roles = false;
    for &(_, q) in queries {
        if all_roles.binary_search(&q.role()).is_err() {
            all_roles.push(q.role());
            all_roles.sort_unstable();
            queries_add_roles = true;
        }
    }

    // Check whether queries introduce extra atoms or roles beyond the core constraints,
    // pre-admitting unique core atoms through `hooks` so duplicate premises never over-allocate.
    let core_atoms_mark = hooks.held();
    let mut core_only_atoms: Vec<u32> = Vec::new();
    let mut atom_scan_ok = true;
    for (ci, c) in cons.iter().enumerate() {
        if (ci > 0 && ci.is_multiple_of(64) && hooks.poll(1))
            || c.filler
                .collect_atoms_unique_admitted(&mut core_only_atoms, None, hooks)
                .is_err()
        {
            atom_scan_ok = false;
            break;
        }
    }
    if atom_scan_ok
        && let Some(fs) = extra.forced_self
        && fs
            .filler
            .collect_atoms_unique_admitted(&mut core_only_atoms, None, hooks)
            .is_err()
    {
        atom_scan_ok = false;
    }
    if atom_scan_ok && let Some(wg) = extra.witness_graph {
        for (wi, (r, f)) in wg.witnesses.iter().enumerate() {
            if wi > 0 && wi.is_multiple_of(64) && hooks.poll(1) {
                atom_scan_ok = false;
                break;
            }
            if core_roles.binary_search(r).is_ok()
                && f.collect_atoms_unique_admitted(&mut core_only_atoms, None, hooks)
                    .is_err()
            {
                atom_scan_ok = false;
                break;
            }
        }
    }
    if !atom_scan_ok {
        drop(core_only_atoms);
        drop(all_roles);
        hooks.release_to(entry_mark);
        return QcrOutcome::Sat {
            entailed: Vec::new(),
            forced_overlap_disjs: Vec::new(),
            incomplete: Some(QcrIncomplete::Stopped),
        };
    }
    let mut queries_add_atoms = false;
    for (qi, &(_, q)) in queries.iter().enumerate() {
        if qi > 0 && qi.is_multiple_of(64) && hooks.poll(1) {
            drop(core_only_atoms);
            drop(all_roles);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
        if q.filler().has_atom_outside(&core_only_atoms) {
            queries_add_atoms = true;
            break;
        }
    }
    drop(core_only_atoms);
    hooks.release_to(core_atoms_mark);

    if !queries_add_roles && !queries_add_atoms {
        let out = solve_role_set(&all_roles, cons, queries, bg, budget, extra, hooks);
        let out_bytes = qcr_outcome_bytes(&out);
        drop(all_roles);
        hooks.release_to(entry_mark.saturating_add(out_bytes));
        return out;
    }

    // Queries add extra roles or atoms: first check core feasibility on `core_roles` alone!
    // This guarantees a core clash is ALWAYS detected on the minimal core (even if queries
    // would push the combined region count over `max_regions`), and also checks overlap coverage.
    let after_all_roles_mark = hooks.held();
    let core_out = solve_role_set(core_roles, cons, &[], bg, budget, extra, hooks);
    let (core_forced_overlaps, core_incomplete) = match core_out {
        QcrOutcome::Unsat => {
            drop(all_roles);
            hooks.release_to(entry_mark);
            return QcrOutcome::Unsat;
        }
        QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs,
            incomplete: Some(QcrIncomplete::Stopped),
        } => {
            drop(entailed);
            let out = QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs,
                incomplete: Some(QcrIncomplete::Stopped),
            };
            let out_bytes = qcr_outcome_bytes(&out);
            drop(all_roles);
            hooks.release_to(entry_mark.saturating_add(out_bytes));
            return out;
        }
        QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs,
            incomplete,
        } => {
            drop(entailed);
            (forced_overlap_disjs, incomplete)
        }
    };
    let core_overlaps_bytes: usize = core_forced_overlaps
        .capacity()
        .saturating_mul(size_of::<Vec<Ex>>())
        .saturating_add(
            core_forced_overlaps
                .iter()
                .map(|v| v.capacity().saturating_mul(size_of::<Ex>()))
                .sum::<usize>(),
        );
    hooks.release_to(after_all_roles_mark.saturating_add(core_overlaps_bytes));

    // Core is feasible (or core itself hit budget). Try combined solve with all queries at once
    // if combined role/atom counts are within budget; if combined hits region/atom/role budget,
    // evaluate each query separately against the core!
    let query_extra = QcrExtra {
        forced_self: extra.forced_self,
        covered_overlaps: None,
        already_active_ex: None,
        witness_graph: extra.witness_graph,
        verify_overlaps: false,
    };
    let combined = solve_role_set(&all_roles, cons, queries, bg, budget, query_extra, hooks);
    drop(all_roles);
    match combined {
        QcrOutcome::Unsat => {
            drop(core_forced_overlaps);
            hooks.release_to(entry_mark);
            return QcrOutcome::Unsat;
        }
        QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs,
            incomplete: None,
        } => {
            drop(forced_overlap_disjs);
            let out = QcrOutcome::Sat {
                entailed,
                forced_overlap_disjs: core_forced_overlaps,
                incomplete: core_incomplete,
            };
            let out_bytes = qcr_outcome_bytes(&out);
            hooks.release_to(entry_mark.saturating_add(out_bytes));
            return out;
        }
        QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs,
            incomplete: Some(QcrIncomplete::Stopped),
        } => {
            drop(forced_overlap_disjs);
            let out = QcrOutcome::Sat {
                entailed,
                forced_overlap_disjs: core_forced_overlaps,
                incomplete: Some(QcrIncomplete::Stopped),
            };
            let out_bytes = qcr_outcome_bytes(&out);
            hooks.release_to(entry_mark.saturating_add(out_bytes));
            return out;
        }
        QcrOutcome::Sat {
            entailed,
            forced_overlap_disjs,
            incomplete: Some(QcrIncomplete::Budget),
        } => {
            drop(entailed);
            drop(forced_overlap_disjs);
            hooks.release_to(entry_mark.saturating_add(core_overlaps_bytes));
        }
    }

    let mut all_entailed: Vec<usize> = Vec::new();
    let mut inc = core_incomplete;
    for &(qi, q) in queries {
        if hooks.poll(1) {
            inc = QcrIncomplete::merge(inc, Some(QcrIncomplete::Stopped));
            break;
        }
        let q_roles_cap = core_roles.len().saturating_add(1);
        let q_roles_bytes = q_roles_cap.saturating_mul(size_of::<Role>());
        if !hooks.take(q_roles_bytes) {
            inc = QcrIncomplete::merge(inc, Some(QcrIncomplete::Stopped));
            break;
        }
        let mut q_roles = Vec::with_capacity(q_roles_cap);
        q_roles.extend_from_slice(core_roles);
        if q_roles.binary_search(&q.role()).is_err() {
            q_roles.push(q.role());
            q_roles.sort_unstable();
        }
        let single_out = solve_role_set(&q_roles, cons, &[(qi, q)], bg, budget, query_extra, hooks);
        drop(q_roles);
        hooks.release(q_roles_bytes);
        match single_out {
            QcrOutcome::Unsat => {
                drop(all_entailed);
                drop(core_forced_overlaps);
                hooks.release_to(entry_mark);
                return QcrOutcome::Unsat;
            }
            QcrOutcome::Sat {
                entailed,
                forced_overlap_disjs,
                incomplete,
            } => {
                let ent_shell = entailed.capacity().saturating_mul(size_of::<usize>());
                let disj_b = forced_overlap_disjs
                    .capacity()
                    .saturating_mul(size_of::<Vec<Ex>>())
                    .saturating_add(
                        forced_overlap_disjs
                            .iter()
                            .map(|v| v.capacity().saturating_mul(size_of::<Ex>()))
                            .sum::<usize>(),
                    );
                drop(forced_overlap_disjs);
                hooks.release(disj_b);
                if !entailed.is_empty() {
                    let Some(old_b) = admit_vec_reserve(&all_entailed, entailed.len(), hooks)
                    else {
                        drop(entailed);
                        hooks.release(ent_shell);
                        inc = QcrIncomplete::merge(inc, Some(QcrIncomplete::Stopped));
                        break;
                    };
                    all_entailed.extend(entailed);
                    hooks.release(old_b.saturating_add(ent_shell));
                } else {
                    drop(entailed);
                    hooks.release(ent_shell);
                }
                inc = QcrIncomplete::merge(inc, incomplete);
                if inc == Some(QcrIncomplete::Stopped) {
                    break;
                }
            }
        }
    }
    let out = QcrOutcome::Sat {
        entailed: all_entailed,
        forced_overlap_disjs: core_forced_overlaps,
        incomplete: inc,
    };
    let out_bytes = qcr_outcome_bytes(&out);
    hooks.release_to(entry_mark.saturating_add(out_bytes));
    out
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

    let atoms = match collect_local_atoms_admitted(
        roles,
        cons,
        extra.forced_self,
        extra.witness_graph,
        &comp_ranges,
        queries,
        bg,
        budget.max_atoms.min(63),
        hooks,
    ) {
        LocalAtomsBuild::Ok(a) => a,
        LocalAtomsBuild::Budget => {
            drop(role_idx);
            drop(role_masks);
            drop(comp_ranges);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Budget),
            };
        }
        LocalAtomsBuild::Stopped => {
            drop(role_idx);
            drop(role_masks);
            drop(comp_ranges);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
    };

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
    let out_bytes = qcr_outcome_bytes(&out);
    drop(atoms);
    drop(role_idx);
    drop(role_masks);
    drop(comp_ranges);
    hooks.release_to(entry_mark.saturating_add(out_bytes));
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
                IlpStatus::Sat(w) => {
                    drop(w);
                    QueryProof::NotEntailed
                }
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
                IlpStatus::Sat(w) => {
                    drop(w);
                    QueryProof::NotEntailed
                }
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
    let atom_map_bytes = hash_table_bytes(na, size_of::<(u32, u32)>());
    if !hooks.take(atom_map_bytes) {
        return QcrOutcome::Sat {
            entailed: Vec::new(),
            forced_overlap_disjs: Vec::new(),
            incomplete: Some(QcrIncomplete::Stopped),
        };
    }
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
            let Some(old_b) = admit_vec_push(&local_subs, hooks) else {
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            };
            local_subs.push((ba, bb));
            hooks.release(old_b);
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
            let Some(old_b) = admit_vec_push(&local_disj, hooks) else {
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            };
            local_disj.push(bits);
            hooks.release(old_b);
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
        let dp_mark = hooks.held();
        let keep_bytes = hash_table_bytes(na, size_of::<u32>());
        if !hooks.take(keep_bytes) {
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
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
        drop(keep_set);
        hooks.release_to(dp_mark);
        match dp_res {
            Err(()) => {
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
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
                    let Some(old_b) = admit_vec_push(&local_clauses, hooks) else {
                        drop(local_clauses);
                        drop(local_disj);
                        drop(local_subs);
                        drop(atom_to_bit);
                        hooks.release_to(entry_mark);
                        return QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: Some(QcrIncomplete::Stopped),
                        };
                    };
                    local_clauses.push((bmask, hmask));
                    hooks.release(old_b);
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
                let Some(old_b) = admit_vec_push(&local_clauses, hooks) else {
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                };
                local_clauses.push((bmask, hmask));
                hooks.release(old_b);
            }
        }
    }

    // Enumerate valid concept truth assignments with early pruning.
    let masks_mark = hooks.held();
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
            drop(concept_masks);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Budget),
            };
        }
        EnumMasksResult::Stopped => {
            drop(concept_masks);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
    }
    let masks_bytes = concept_masks.capacity().saturating_mul(size_of::<u64>());

    // Combine `(role_mask, concept_mask)` into surviving Venn regions, filtering by ranges
    // and zero upper bounds (`≤ 0 r.F`, including `∀r.G`).
    let mut zero_cons: Vec<(usize, &FillerExpr)> = Vec::new();
    for c in cons {
        if c.kind == CardKind::Max && c.n == 0 {
            let Some(old_b) = admit_vec_push(&zero_cons, hooks) else {
                drop(zero_cons);
                drop(concept_masks);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            };
            zero_cons.push((role_idx[&c.role], &c.filler));
            hooks.release(old_b);
        }
    }
    let zero_cons_bytes = zero_cons
        .capacity()
        .saturating_mul(size_of::<(usize, &FillerExpr)>());

    let mut regions: Vec<(u64, u64)> = Vec::new();
    let mut pair_steps = 0usize;
    for &rm in role_masks {
        for &cm in &concept_masks {
            pair_steps += 1;
            if pair_steps.is_multiple_of(64) && hooks.poll(1) {
                drop(regions);
                drop(zero_cons);
                drop(concept_masks);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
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
            let Some(old_b) = admit_vec_push(&regions, hooks) else {
                drop(regions);
                drop(zero_cons);
                drop(concept_masks);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            };
            regions.push((rm, cm));
            hooks.release(old_b);
            if regions.len() > budget.max_regions {
                drop(regions);
                drop(zero_cons);
                drop(concept_masks);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Budget),
                };
            }
        }
    }
    // `concept_masks` and `zero_cons` are no longer needed once `regions` is built; drop
    // them immediately and release their exact credit so `regions` stays covered cleanly.
    let regions_bytes = regions.capacity().saturating_mul(size_of::<(u64, u64)>());
    drop(zero_cons);
    drop(concept_masks);
    hooks.release_to(masks_mark.saturating_add(regions_bytes));
    let _ = (masks_bytes, zero_cons_bytes);

    let nvars = regions.len();
    let matching_vars =
        |role: Role, filler: &FillerExpr, hooks: &mut HookTracker<'_>| -> Option<Vec<usize>> {
            let ri = role_idx[&role];
            let mut vars = Vec::new();
            for (vi, &(rm, cm)) in regions.iter().enumerate() {
                if (rm >> ri) & 1 != 0 && filler.eval(&atom_to_bit, cm) {
                    let Some(old_b) = admit_vec_push(&vars, hooks) else {
                        let cap_b = vars.capacity().saturating_mul(size_of::<usize>());
                        drop(vars);
                        hooks.release(cap_b);
                        return None;
                    };
                    vars.push(vi);
                    hooks.release(old_b);
                }
            }
            Some(vars)
        };

    // Build linear constraints over `x_0..x_{nvars-1} >= 0`, coalescing tight `(min, max)`
    // bounds on identical variable sets into a single `Sense::Eq` row (e.g. `=n R.C`),
    // admitting staging maps/lists BEFORE allocating and dropping them before releasing credit.
    let staging_mark = hooks.held();
    let stage_est = cons
        .len()
        .saturating_add(bg.atom_caps.len())
        .saturating_add(1);
    let stage_init_bytes = stage_est.saturating_mul(size_of::<Vec<usize>>());
    if !hooks.take(stage_init_bytes) {
        drop(regions);
        drop(local_clauses);
        drop(local_disj);
        drop(local_subs);
        drop(atom_to_bit);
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
    let mut bounds_table_bytes = 0usize;

    // Note: `vars` passed to `record_bound` already has its capacity admitted on `hooks`.
    let record_bound = |vars: Vec<usize>,
                        is_min: bool,
                        bound: u128,
                        bounds_by_vars: &mut FxHashMap<Vec<usize>, (u128, u128)>,
                        var_order: &mut Vec<Vec<usize>>,
                        bounds_cap: &mut usize,
                        bounds_table_bytes: &mut usize,
                        hooks: &mut HookTracker<'_>|
     -> bool {
        let vars_cap_b = vars.capacity().saturating_mul(size_of::<usize>());
        if let Some(entry) = bounds_by_vars.get_mut(&vars) {
            if is_min {
                entry.0 = entry.0.max(bound);
            } else {
                entry.1 = entry.1.min(bound);
            }
            drop(vars);
            hooks.release(vars_cap_b);
            return true;
        }
        let clone_bytes = vars.len().saturating_mul(size_of::<usize>());
        if clone_bytes > 0 && !hooks.take(clone_bytes) {
            drop(vars);
            hooks.release(vars_cap_b);
            return false;
        }
        let Some(order_old_b) = admit_vec_push(var_order, hooks) else {
            drop(vars);
            hooks.release(vars_cap_b.saturating_add(clone_bytes));
            return false;
        };
        let Some(map_old_b) = admit_map_grow::<Vec<usize>, (u128, u128)>(
            bounds_by_vars.len(),
            bounds_cap,
            bounds_table_bytes,
            hooks,
        ) else {
            drop(vars);
            hooks.release(vars_cap_b.saturating_add(clone_bytes));
            return false;
        };
        let init = if is_min {
            (bound, u128::MAX)
        } else {
            (0, bound)
        };
        bounds_by_vars.insert(vars.clone(), init);
        hooks.release(map_old_b);
        var_order.push(vars);
        hooks.release(order_old_b);
        true
    };

    for (ci, c) in cons.iter().enumerate() {
        if ci.is_multiple_of(32) && hooks.poll(1) {
            drop(bounds_by_vars);
            drop(var_order);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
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
        let Some(vars) = matching_vars(c.role, &c.filler, hooks) else {
            drop(bounds_by_vars);
            drop(var_order);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        };
        match c.kind {
            CardKind::Min => {
                if c.n == 0 {
                    let b = vars.capacity().saturating_mul(size_of::<usize>());
                    drop(vars);
                    hooks.release(b);
                    continue;
                }
                if vars.is_empty() {
                    drop(vars);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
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
                    &mut bounds_table_bytes,
                    hooks,
                ) {
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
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
                    drop(vars);
                    continue;
                }
                if !record_bound(
                    vars,
                    false,
                    u128::from(c.n),
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    &mut bounds_table_bytes,
                    hooks,
                ) {
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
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
                    let Some(old_b) = admit_vec_push(&vars, hooks) else {
                        drop(vars);
                        drop(bounds_by_vars);
                        drop(var_order);
                        drop(regions);
                        drop(local_clauses);
                        drop(local_disj);
                        drop(local_subs);
                        drop(atom_to_bit);
                        hooks.release_to(entry_mark);
                        return QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: Some(QcrIncomplete::Stopped),
                        };
                    };
                    vars.push(vi);
                    hooks.release(old_b);
                }
            }
            if vars.is_empty() {
                drop(vars);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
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
                &mut bounds_table_bytes,
                hooks,
            ) {
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
        }
    }

    // Add exact chromatic & chromatic-Hall lower bounds for connected components of the
    // witness inequality graph `WitnessGraph`, and retain non-trivial components for
    // post-ILP list-coloring verification against `sat_witness`.
    type VerifyComp = (Vec<Vec<usize>>, Vec<Vec<usize>>);
    let mut witness_verify_comps: Vec<VerifyComp> = Vec::new();
    let mut witness_graph_abstracted = false;
    if let Some(wg) = extra.witness_graph
        && !wg.is_empty()
    {
        if wg.abstracted {
            witness_graph_abstracted = true;
        }
        let nw = wg.witnesses.len();
        let wg_meta_bytes = nw
            .saturating_mul(size_of::<usize>())
            .saturating_add(nw.saturating_mul(size_of::<Vec<usize>>()))
            .saturating_add(nw.saturating_mul(size_of::<bool>()));
        if nw > 0 && !hooks.take(wg_meta_bytes) {
            drop(witness_verify_comps);
            drop(bounds_by_vars);
            drop(var_order);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
        let mut comp_w_idx: Vec<usize> = vec![usize::MAX; nw];
        let mut local_w_vars: Vec<Vec<usize>> = Vec::new();
        for (wi, (r, f)) in wg.witnesses.iter().enumerate() {
            if wi.is_multiple_of(16) && hooks.poll(1) {
                drop(local_w_vars);
                drop(comp_w_idx);
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
            if !role_idx.contains_key(r) {
                continue;
            }
            let Some(vs) = matching_vars(*r, f, hooks) else {
                drop(local_w_vars);
                drop(comp_w_idx);
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            };
            if vs.is_empty() {
                drop(vs);
                drop(local_w_vars);
                drop(comp_w_idx);
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Unsat;
            }
            let li = local_w_vars.len();
            comp_w_idx[wi] = li;
            let Some(old_b) = admit_vec_push(&local_w_vars, hooks) else {
                drop(vs);
                drop(local_w_vars);
                drop(comp_w_idx);
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            };
            local_w_vars.push(vs);
            hooks.release(old_b);
        }
        let sorted_slices_overlap = |a: &[usize], b: &[usize]| -> bool {
            let mut ia = 0usize;
            let mut ib = 0usize;
            while ia < a.len() && ib < b.len() {
                match a[ia].cmp(&b[ib]) {
                    Ordering::Equal => return true,
                    Ordering::Less => ia += 1,
                    Ordering::Greater => ib += 1,
                }
            }
            false
        };
        let nloc = local_w_vars.len();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nloc];
        for (ei, &(u, v)) in wg.edges.iter().enumerate() {
            if ei.is_multiple_of(32) && hooks.poll(1) {
                drop(adj);
                drop(local_w_vars);
                drop(comp_w_idx);
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
            let lu = comp_w_idx[u];
            let lv = comp_w_idx[v];
            // An inequality edge `(u, v)` is identically satisfied whenever `V_u ∩ V_v = ∅`
            // because `u` and `v` can never occupy the same Venn-region slot.
            if lu != usize::MAX
                && lv != usize::MAX
                && lu != lv
                && sorted_slices_overlap(&local_w_vars[lu], &local_w_vars[lv])
            {
                let Some(old_a) = admit_vec_push(&adj[lu], hooks) else {
                    drop(adj);
                    drop(local_w_vars);
                    drop(comp_w_idx);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                };
                adj[lu].push(lv);
                hooks.release(old_a);
                let Some(old_b) = admit_vec_push(&adj[lv], hooks) else {
                    drop(adj);
                    drop(local_w_vars);
                    drop(comp_w_idx);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                };
                adj[lv].push(lu);
                hooks.release(old_b);
            }
        }
        for nbrs in &mut adj {
            nbrs.sort_unstable();
            nbrs.dedup();
        }
        drop(comp_w_idx);

        // Partition `0..nloc` into connected components of `adj`.
        let mut seen = vec![false; nloc];
        let mut bfs: Vec<usize> = Vec::new();
        for start in 0..nloc {
            if seen[start] {
                continue;
            }
            if hooks.poll(1) {
                drop(bfs);
                drop(seen);
                drop(adj);
                drop(local_w_vars);
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
            seen[start] = true;
            bfs.clear();
            let Some(old_b) = admit_vec_push(&bfs, hooks) else {
                drop(bfs);
                drop(seen);
                drop(adj);
                drop(local_w_vars);
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            };
            bfs.push(start);
            hooks.release(old_b);
            let mut head = 0usize;
            while head < bfs.len() {
                if head.is_multiple_of(16) && hooks.poll(1) {
                    drop(bfs);
                    drop(seen);
                    drop(adj);
                    drop(local_w_vars);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                let u = bfs[head];
                head += 1;
                for &v in &adj[u] {
                    if !seen[v] {
                        seen[v] = true;
                        let Some(old_b) = admit_vec_push(&bfs, hooks) else {
                            drop(bfs);
                            drop(seen);
                            drop(adj);
                            drop(local_w_vars);
                            drop(witness_verify_comps);
                            drop(bounds_by_vars);
                            drop(var_order);
                            drop(regions);
                            drop(local_clauses);
                            drop(local_disj);
                            drop(local_subs);
                            drop(atom_to_bit);
                            hooks.release_to(entry_mark);
                            return QcrOutcome::Sat {
                                entailed: Vec::new(),
                                forced_overlap_disjs: Vec::new(),
                                incomplete: Some(QcrIncomplete::Stopped),
                            };
                        };
                        bfs.push(v);
                        hooks.release(old_b);
                    }
                }
            }
            if bfs.len() == 1 {
                let u = bfs[0];
                let vs_b = local_w_vars[u].len().saturating_mul(size_of::<usize>());
                if !hooks.take(vs_b) {
                    drop(bfs);
                    drop(seen);
                    drop(adj);
                    drop(local_w_vars);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                let vs = local_w_vars[u].clone();
                if !record_bound(
                    vs,
                    true,
                    1,
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    &mut bounds_table_bytes,
                    hooks,
                ) {
                    drop(bfs);
                    drop(seen);
                    drop(adj);
                    drop(local_w_vars);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                continue;
            }

            // Build compact component-local graph `0..ck`.
            let ck = bfs.len();
            let comp_build_bytes = nloc
                .saturating_mul(size_of::<usize>())
                .saturating_add(ck.saturating_mul(size_of::<Vec<usize>>()).saturating_mul(2));
            if !hooks.take(comp_build_bytes) {
                drop(bfs);
                drop(seen);
                drop(adj);
                drop(local_w_vars);
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
            let mut to_c = vec![usize::MAX; nloc];
            for (ci, &u) in bfs.iter().enumerate() {
                to_c[u] = ci;
            }
            let mut comp_adj: Vec<Vec<usize>> = Vec::with_capacity(ck);
            let mut comp_vars: Vec<Vec<usize>> = Vec::with_capacity(ck);
            for &u in &bfs {
                let mut nbrs: Vec<usize> = Vec::new();
                for &v in &adj[u] {
                    let cv = to_c[v];
                    if cv != usize::MAX {
                        let Some(old_b) = admit_vec_push(&nbrs, hooks) else {
                            drop(nbrs);
                            drop(comp_adj);
                            drop(comp_vars);
                            drop(to_c);
                            drop(bfs);
                            drop(seen);
                            drop(adj);
                            drop(local_w_vars);
                            drop(witness_verify_comps);
                            drop(bounds_by_vars);
                            drop(var_order);
                            drop(regions);
                            drop(local_clauses);
                            drop(local_disj);
                            drop(local_subs);
                            drop(atom_to_bit);
                            hooks.release_to(entry_mark);
                            return QcrOutcome::Sat {
                                entailed: Vec::new(),
                                forced_overlap_disjs: Vec::new(),
                                incomplete: Some(QcrIncomplete::Stopped),
                            };
                        };
                        nbrs.push(cv);
                        hooks.release(old_b);
                    }
                }
                comp_adj.push(nbrs);
                let vb = local_w_vars[u].len().saturating_mul(size_of::<usize>());
                if vb > 0 && !hooks.take(vb) {
                    drop(comp_adj);
                    drop(comp_vars);
                    drop(to_c);
                    drop(bfs);
                    drop(seen);
                    drop(adj);
                    drop(local_w_vars);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                comp_vars.push(local_w_vars[u].clone());
            }
            drop(to_c);
            hooks.release(nloc.saturating_mul(size_of::<usize>()));

            // Group vertices in this component by identical allowed region set `V_i`.
            let mut groups: Vec<(usize, Vec<usize>)> = Vec::new(); // (rep_idx, member_indices)
            for ci in 0..ck {
                if let Some((_, members)) = groups
                    .iter_mut()
                    .find(|(rep, _)| comp_vars[*rep] == comp_vars[ci])
                {
                    let Some(old_b) = admit_vec_push(members, hooks) else {
                        drop(groups);
                        drop(comp_adj);
                        drop(comp_vars);
                        drop(bfs);
                        drop(seen);
                        drop(adj);
                        drop(local_w_vars);
                        drop(witness_verify_comps);
                        drop(bounds_by_vars);
                        drop(var_order);
                        drop(regions);
                        drop(local_clauses);
                        drop(local_disj);
                        drop(local_subs);
                        drop(atom_to_bit);
                        hooks.release_to(entry_mark);
                        return QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: Some(QcrIncomplete::Stopped),
                        };
                    };
                    members.push(ci);
                    hooks.release(old_b);
                } else {
                    let Some(old_b) = admit_vec_push(&groups, hooks) else {
                        drop(groups);
                        drop(comp_adj);
                        drop(comp_vars);
                        drop(bfs);
                        drop(seen);
                        drop(adj);
                        drop(local_w_vars);
                        drop(witness_verify_comps);
                        drop(bounds_by_vars);
                        drop(var_order);
                        drop(regions);
                        drop(local_clauses);
                        drop(local_disj);
                        drop(local_subs);
                        drop(atom_to_bit);
                        hooks.release_to(entry_mark);
                        return QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: Some(QcrIncomplete::Stopped),
                        };
                    };
                    if !hooks.take(size_of::<usize>()) {
                        drop(groups);
                        drop(comp_adj);
                        drop(comp_vars);
                        drop(bfs);
                        drop(seen);
                        drop(adj);
                        drop(local_w_vars);
                        drop(witness_verify_comps);
                        drop(bounds_by_vars);
                        drop(var_order);
                        drop(regions);
                        drop(local_clauses);
                        drop(local_disj);
                        drop(local_subs);
                        drop(atom_to_bit);
                        hooks.release_to(entry_mark);
                        return QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: Some(QcrIncomplete::Stopped),
                        };
                    }
                    groups.push((ci, vec![ci]));
                    hooks.release(old_b);
                }
            }

            let ng = groups.len();
            let mut need_verify = false;
            if ng == 1 {
                let (rep, ref members) = groups[0];
                let chi = match induced_chromatic_number(members, &comp_adj, hooks) {
                    ChromaticResult::Exact(c) => c,
                    ChromaticResult::LowerBound(c) => {
                        need_verify = true;
                        c
                    }
                    ChromaticResult::Stopped => {
                        drop(groups);
                        drop(comp_adj);
                        drop(comp_vars);
                        drop(bfs);
                        drop(seen);
                        drop(adj);
                        drop(local_w_vars);
                        drop(witness_verify_comps);
                        drop(bounds_by_vars);
                        drop(var_order);
                        drop(regions);
                        drop(local_clauses);
                        drop(local_disj);
                        drop(local_subs);
                        drop(atom_to_bit);
                        hooks.release_to(entry_mark);
                        return QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: Some(QcrIncomplete::Stopped),
                        };
                    }
                };
                let vb = comp_vars[rep].len().saturating_mul(size_of::<usize>());
                if vb > 0 && !hooks.take(vb) {
                    drop(groups);
                    drop(comp_adj);
                    drop(comp_vars);
                    drop(bfs);
                    drop(seen);
                    drop(adj);
                    drop(local_w_vars);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                let vs = comp_vars[rep].clone();
                if !record_bound(
                    vs,
                    true,
                    chi as u128,
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    &mut bounds_table_bytes,
                    hooks,
                ) {
                    drop(groups);
                    drop(comp_adj);
                    drop(comp_vars);
                    drop(bfs);
                    drop(seen);
                    drop(adj);
                    drop(local_w_vars);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
            } else {
                // Multi-bucket component: emit chromatic Hall subset lower bounds (exact for
                // `ng <= 6`, per-group + full component for `ng > 6`) AND verify list coloring
                // against `sat_witness` after ILP.
                need_verify = true;
                const MAX_HALL_GROUPS: usize = 6;
                let masks_iter_end: u32 = if ng <= MAX_HALL_GROUPS { 1u32 << ng } else { 0 };
                if ng <= MAX_HALL_GROUPS {
                    for mask in 1u32..masks_iter_end {
                        if hooks.poll(1) {
                            drop(groups);
                            drop(comp_adj);
                            drop(comp_vars);
                            drop(bfs);
                            drop(seen);
                            drop(adj);
                            drop(local_w_vars);
                            drop(witness_verify_comps);
                            drop(bounds_by_vars);
                            drop(var_order);
                            drop(regions);
                            drop(local_clauses);
                            drop(local_disj);
                            drop(local_subs);
                            drop(atom_to_bit);
                            hooks.release_to(entry_mark);
                            return QcrOutcome::Sat {
                                entailed: Vec::new(),
                                forced_overlap_disjs: Vec::new(),
                                incomplete: Some(QcrIncomplete::Stopped),
                            };
                        }
                        let mut sub_nodes: Vec<usize> = Vec::new();
                        let mut union_vars: Vec<usize> = Vec::new();
                        for (bit, (rep, members)) in groups.iter().enumerate() {
                            if (mask >> bit) & 1 != 0 {
                                let Some(old_n) =
                                    admit_vec_reserve(&sub_nodes, members.len(), hooks)
                                else {
                                    drop(sub_nodes);
                                    drop(union_vars);
                                    drop(groups);
                                    drop(comp_adj);
                                    drop(comp_vars);
                                    drop(bfs);
                                    drop(seen);
                                    drop(adj);
                                    drop(local_w_vars);
                                    drop(witness_verify_comps);
                                    drop(bounds_by_vars);
                                    drop(var_order);
                                    drop(regions);
                                    drop(local_clauses);
                                    drop(local_disj);
                                    drop(local_subs);
                                    drop(atom_to_bit);
                                    hooks.release_to(entry_mark);
                                    return QcrOutcome::Sat {
                                        entailed: Vec::new(),
                                        forced_overlap_disjs: Vec::new(),
                                        incomplete: Some(QcrIncomplete::Stopped),
                                    };
                                };
                                sub_nodes.extend_from_slice(members);
                                hooks.release(old_n);
                                let Some(old_v) =
                                    admit_vec_reserve(&union_vars, comp_vars[*rep].len(), hooks)
                                else {
                                    drop(sub_nodes);
                                    drop(union_vars);
                                    drop(groups);
                                    drop(comp_adj);
                                    drop(comp_vars);
                                    drop(bfs);
                                    drop(seen);
                                    drop(adj);
                                    drop(local_w_vars);
                                    drop(witness_verify_comps);
                                    drop(bounds_by_vars);
                                    drop(var_order);
                                    drop(regions);
                                    drop(local_clauses);
                                    drop(local_disj);
                                    drop(local_subs);
                                    drop(atom_to_bit);
                                    hooks.release_to(entry_mark);
                                    return QcrOutcome::Sat {
                                        entailed: Vec::new(),
                                        forced_overlap_disjs: Vec::new(),
                                        incomplete: Some(QcrIncomplete::Stopped),
                                    };
                                };
                                union_vars.extend_from_slice(&comp_vars[*rep]);
                                hooks.release(old_v);
                            }
                        }
                        let chi = match induced_chromatic_number(&sub_nodes, &comp_adj, hooks) {
                            ChromaticResult::Exact(c) | ChromaticResult::LowerBound(c) => c,
                            ChromaticResult::Stopped => {
                                drop(sub_nodes);
                                drop(union_vars);
                                drop(groups);
                                drop(comp_adj);
                                drop(comp_vars);
                                drop(bfs);
                                drop(seen);
                                drop(adj);
                                drop(local_w_vars);
                                drop(witness_verify_comps);
                                drop(bounds_by_vars);
                                drop(var_order);
                                drop(regions);
                                drop(local_clauses);
                                drop(local_disj);
                                drop(local_subs);
                                drop(atom_to_bit);
                                hooks.release_to(entry_mark);
                                return QcrOutcome::Sat {
                                    entailed: Vec::new(),
                                    forced_overlap_disjs: Vec::new(),
                                    incomplete: Some(QcrIncomplete::Stopped),
                                };
                            }
                        };
                        let sn_b = sub_nodes.capacity().saturating_mul(size_of::<usize>());
                        drop(sub_nodes);
                        hooks.release(sn_b);
                        union_vars.sort_unstable();
                        union_vars.dedup();
                        if !record_bound(
                            union_vars,
                            true,
                            chi as u128,
                            &mut bounds_by_vars,
                            &mut var_order,
                            &mut bounds_cap,
                            &mut bounds_table_bytes,
                            hooks,
                        ) {
                            drop(groups);
                            drop(comp_adj);
                            drop(comp_vars);
                            drop(bfs);
                            drop(seen);
                            drop(adj);
                            drop(local_w_vars);
                            drop(witness_verify_comps);
                            drop(bounds_by_vars);
                            drop(var_order);
                            drop(regions);
                            drop(local_clauses);
                            drop(local_disj);
                            drop(local_subs);
                            drop(atom_to_bit);
                            hooks.release_to(entry_mark);
                            return QcrOutcome::Sat {
                                entailed: Vec::new(),
                                forced_overlap_disjs: Vec::new(),
                                incomplete: Some(QcrIncomplete::Stopped),
                            };
                        }
                    }
                } else {
                    // Emit per-group bounds + full-component chromatic lower bound.
                    for (rep, members) in &groups {
                        let chi = match induced_chromatic_number(members, &comp_adj, hooks) {
                            ChromaticResult::Exact(c) | ChromaticResult::LowerBound(c) => c,
                            ChromaticResult::Stopped => {
                                drop(groups);
                                drop(comp_adj);
                                drop(comp_vars);
                                drop(bfs);
                                drop(seen);
                                drop(adj);
                                drop(local_w_vars);
                                drop(witness_verify_comps);
                                drop(bounds_by_vars);
                                drop(var_order);
                                drop(regions);
                                drop(local_clauses);
                                drop(local_disj);
                                drop(local_subs);
                                drop(atom_to_bit);
                                hooks.release_to(entry_mark);
                                return QcrOutcome::Sat {
                                    entailed: Vec::new(),
                                    forced_overlap_disjs: Vec::new(),
                                    incomplete: Some(QcrIncomplete::Stopped),
                                };
                            }
                        };
                        let vb = comp_vars[*rep].len().saturating_mul(size_of::<usize>());
                        if vb > 0 && !hooks.take(vb) {
                            drop(groups);
                            drop(comp_adj);
                            drop(comp_vars);
                            drop(bfs);
                            drop(seen);
                            drop(adj);
                            drop(local_w_vars);
                            drop(witness_verify_comps);
                            drop(bounds_by_vars);
                            drop(var_order);
                            drop(regions);
                            drop(local_clauses);
                            drop(local_disj);
                            drop(local_subs);
                            drop(atom_to_bit);
                            hooks.release_to(entry_mark);
                            return QcrOutcome::Sat {
                                entailed: Vec::new(),
                                forced_overlap_disjs: Vec::new(),
                                incomplete: Some(QcrIncomplete::Stopped),
                            };
                        }
                        if !record_bound(
                            comp_vars[*rep].clone(),
                            true,
                            chi as u128,
                            &mut bounds_by_vars,
                            &mut var_order,
                            &mut bounds_cap,
                            &mut bounds_table_bytes,
                            hooks,
                        ) {
                            drop(groups);
                            drop(comp_adj);
                            drop(comp_vars);
                            drop(bfs);
                            drop(seen);
                            drop(adj);
                            drop(local_w_vars);
                            drop(witness_verify_comps);
                            drop(bounds_by_vars);
                            drop(var_order);
                            drop(regions);
                            drop(local_clauses);
                            drop(local_disj);
                            drop(local_subs);
                            drop(atom_to_bit);
                            hooks.release_to(entry_mark);
                            return QcrOutcome::Sat {
                                entailed: Vec::new(),
                                forced_overlap_disjs: Vec::new(),
                                incomplete: Some(QcrIncomplete::Stopped),
                            };
                        }
                    }
                    let all_nodes: Vec<usize> = (0..ck).collect();
                    let all_chi = match induced_chromatic_number(&all_nodes, &comp_adj, hooks) {
                        ChromaticResult::Exact(c) | ChromaticResult::LowerBound(c) => c,
                        ChromaticResult::Stopped => {
                            drop(all_nodes);
                            drop(groups);
                            drop(comp_adj);
                            drop(comp_vars);
                            drop(bfs);
                            drop(seen);
                            drop(adj);
                            drop(local_w_vars);
                            drop(witness_verify_comps);
                            drop(bounds_by_vars);
                            drop(var_order);
                            drop(regions);
                            drop(local_clauses);
                            drop(local_disj);
                            drop(local_subs);
                            drop(atom_to_bit);
                            hooks.release_to(entry_mark);
                            return QcrOutcome::Sat {
                                entailed: Vec::new(),
                                forced_overlap_disjs: Vec::new(),
                                incomplete: Some(QcrIncomplete::Stopped),
                            };
                        }
                    };
                    drop(all_nodes);
                    let mut union_vars: Vec<usize> = Vec::new();
                    for (rep, _) in &groups {
                        let Some(old_v) =
                            admit_vec_reserve(&union_vars, comp_vars[*rep].len(), hooks)
                        else {
                            drop(union_vars);
                            drop(groups);
                            drop(comp_adj);
                            drop(comp_vars);
                            drop(bfs);
                            drop(seen);
                            drop(adj);
                            drop(local_w_vars);
                            drop(witness_verify_comps);
                            drop(bounds_by_vars);
                            drop(var_order);
                            drop(regions);
                            drop(local_clauses);
                            drop(local_disj);
                            drop(local_subs);
                            drop(atom_to_bit);
                            hooks.release_to(entry_mark);
                            return QcrOutcome::Sat {
                                entailed: Vec::new(),
                                forced_overlap_disjs: Vec::new(),
                                incomplete: Some(QcrIncomplete::Stopped),
                            };
                        };
                        union_vars.extend_from_slice(&comp_vars[*rep]);
                        hooks.release(old_v);
                    }
                    union_vars.sort_unstable();
                    union_vars.dedup();
                    if !record_bound(
                        union_vars,
                        true,
                        all_chi as u128,
                        &mut bounds_by_vars,
                        &mut var_order,
                        &mut bounds_cap,
                        &mut bounds_table_bytes,
                        hooks,
                    ) {
                        drop(groups);
                        drop(comp_adj);
                        drop(comp_vars);
                        drop(bfs);
                        drop(seen);
                        drop(adj);
                        drop(local_w_vars);
                        drop(witness_verify_comps);
                        drop(bounds_by_vars);
                        drop(var_order);
                        drop(regions);
                        drop(local_clauses);
                        drop(local_disj);
                        drop(local_subs);
                        drop(atom_to_bit);
                        hooks.release_to(entry_mark);
                        return QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: Some(QcrIncomplete::Stopped),
                        };
                    }
                }
            }

            let groups_b: usize = groups
                .capacity()
                .saturating_mul(size_of::<(usize, Vec<usize>)>())
                .saturating_add(
                    groups
                        .iter()
                        .map(|(_, m)| m.capacity().saturating_mul(size_of::<usize>()))
                        .sum::<usize>(),
                );
            drop(groups);
            hooks.release(groups_b);

            if need_verify {
                let Some(old_b) = admit_vec_push(&witness_verify_comps, hooks) else {
                    drop(comp_adj);
                    drop(comp_vars);
                    drop(bfs);
                    drop(seen);
                    drop(adj);
                    drop(local_w_vars);
                    drop(witness_verify_comps);
                    drop(bounds_by_vars);
                    drop(var_order);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                };
                witness_verify_comps.push((comp_adj, comp_vars));
                hooks.release(old_b);
            } else {
                let ca_b: usize = comp_adj
                    .capacity()
                    .saturating_mul(size_of::<Vec<usize>>())
                    .saturating_add(
                        comp_adj
                            .iter()
                            .map(|v| v.capacity().saturating_mul(size_of::<usize>()))
                            .sum::<usize>(),
                    );
                let cv_b: usize = comp_vars
                    .capacity()
                    .saturating_mul(size_of::<Vec<usize>>())
                    .saturating_add(
                        comp_vars
                            .iter()
                            .map(|v| v.capacity().saturating_mul(size_of::<usize>()))
                            .sum::<usize>(),
                    );
                drop(comp_adj);
                drop(comp_vars);
                hooks.release(ca_b.saturating_add(cv_b));
            }
        }
        drop(bfs);
        drop(seen);
        drop(adj);
        drop(local_w_vars);
    }

    // Add optional finite cardinality upper bounds on atoms (e.g. nominal sets).
    for &(atom, cap) in &bg.atom_caps {
        if let Some(&bit) = atom_to_bit.get(&atom) {
            let mut vars: Vec<usize> = Vec::new();
            for (vi, &(_, cm)) in regions.iter().enumerate() {
                if (cm >> bit) & 1 != 0 {
                    let Some(old_b) = admit_vec_push(&vars, hooks) else {
                        drop(vars);
                        drop(witness_verify_comps);
                        drop(bounds_by_vars);
                        drop(var_order);
                        drop(regions);
                        drop(local_clauses);
                        drop(local_disj);
                        drop(local_subs);
                        drop(atom_to_bit);
                        hooks.release_to(entry_mark);
                        return QcrOutcome::Sat {
                            entailed: Vec::new(),
                            forced_overlap_disjs: Vec::new(),
                            incomplete: Some(QcrIncomplete::Stopped),
                        };
                    };
                    vars.push(vi);
                    hooks.release(old_b);
                }
            }
            if !vars.is_empty()
                && !record_bound(
                    vars,
                    false,
                    u128::from(cap),
                    &mut bounds_by_vars,
                    &mut var_order,
                    &mut bounds_cap,
                    &mut bounds_table_bytes,
                    hooks,
                )
            {
                drop(witness_verify_comps);
                drop(bounds_by_vars);
                drop(var_order);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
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
            drop(witness_verify_comps);
            drop(bounds_by_vars);
            drop(var_order);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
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
        drop(witness_verify_comps);
        drop(bounds_by_vars);
        drop(var_order);
        drop(regions);
        drop(local_clauses);
        drop(local_disj);
        drop(local_subs);
        drop(atom_to_bit);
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
    let verify_comps_bytes: usize = witness_verify_comps
        .capacity()
        .saturating_mul(size_of::<(Vec<Vec<usize>>, Vec<Vec<usize>>)>())
        .saturating_add(
            witness_verify_comps
                .iter()
                .map(|(a, v)| {
                    a.capacity()
                        .saturating_mul(size_of::<Vec<usize>>())
                        .saturating_add(
                            a.iter()
                                .map(|x| x.capacity().saturating_mul(size_of::<usize>()))
                                .sum::<usize>(),
                        )
                        .saturating_add(v.capacity().saturating_mul(size_of::<Vec<usize>>()))
                        .saturating_add(
                            v.iter()
                                .map(|x| x.capacity().saturating_mul(size_of::<usize>()))
                                .sum::<usize>(),
                        )
                })
                .sum::<usize>(),
        );
    // Keep only `lin_bytes + verify_comps_bytes` above `staging_mark` now that staging maps are dropped.
    hooks.release_to(
        staging_mark
            .saturating_add(lin_bytes)
            .saturating_add(verify_comps_bytes),
    );

    // 1. Check exact integer feasibility (clash detection). `solve_ilp_tracked` returns
    // `Sat(w)` with `w`'s capacity bytes already retained on `hooks`.
    let sat_witness = match solve_ilp_tracked(nvars, &lin_cons, budget, hooks) {
        IlpStatus::Unsat => {
            drop(lin_cons);
            drop(witness_verify_comps);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Unsat;
        }
        IlpStatus::Sat(w) => w,
        IlpStatus::Budget => {
            drop(lin_cons);
            drop(witness_verify_comps);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Budget),
            };
        }
        IlpStatus::Stopped => {
            drop(lin_cons);
            drop(witness_verify_comps);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
    };

    // 1a. Verify proper list-coloring of non-trivial WitnessGraph components against `sat_witness`.
    if witness_graph_abstracted {
        local_incomplete = QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Budget));
    }
    for (comp_adj, comp_vars) in &witness_verify_comps {
        match verify_witness_list_coloring(comp_adj, comp_vars, &sat_witness, hooks) {
            ColoringVerify::Verified => {}
            ColoringVerify::Unverified => {
                local_incomplete =
                    QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Budget));
            }
            ColoringVerify::Stopped => {
                drop(sat_witness);
                drop(lin_cons);
                drop(witness_verify_comps);
                drop(regions);
                drop(local_clauses);
                drop(local_disj);
                drop(local_subs);
                drop(atom_to_bit);
                hooks.release_to(entry_mark);
                return QcrOutcome::Sat {
                    entailed: Vec::new(),
                    forced_overlap_disjs: Vec::new(),
                    incomplete: Some(QcrIncomplete::Stopped),
                };
            }
        }
    }
    drop(witness_verify_comps);
    hooks.release(verify_comps_bytes);

    // 1b. Soundness & forced-disjunction check for positive multi-atom overlaps (`>= 2` atoms)
    // and signed regions where upper-bounded / negatively-constrained atoms are false (`¬D`).
    // All local buffers are admitted BEFORE allocation and dropped BEFORE releasing credit.
    let mut forced_overlap_disjs: Vec<Vec<Ex>> = Vec::new();
    let mut forced_disjs_bytes = 0usize;
    if extra.verify_overlaps
        && let Some(covered) = extra.covered_overlaps
    {
        fn mark_filler_atoms(
            expr: &FillerExpr,
            only_under_not: bool,
            under_not: bool,
            atom_to_bit: &FxHashMap<u32, u32>,
            mask: &mut u64,
        ) {
            match expr {
                FillerExpr::Top | FillerExpr::Bot => {}
                FillerExpr::Atom(a) => {
                    if (!only_under_not || under_not)
                        && let Some(&b) = atom_to_bit.get(a)
                    {
                        *mask |= 1u64 << b;
                    }
                }
                FillerExpr::Not(inner) => {
                    mark_filler_atoms(inner, only_under_not, true, atom_to_bit, mask);
                }
                FillerExpr::And(ps) | FillerExpr::Or(ps) => {
                    for p in ps {
                        mark_filler_atoms(p, only_under_not, under_not, atom_to_bit, mask);
                    }
                }
            }
        }

        let mut neg_relevant_mask = 0u64;
        for c in cons {
            if c.kind == CardKind::Max && !matches!(c.filler, FillerExpr::Top) {
                mark_filler_atoms(
                    &c.filler,
                    false,
                    false,
                    &atom_to_bit,
                    &mut neg_relevant_mask,
                );
            } else {
                mark_filler_atoms(&c.filler, true, false, &atom_to_bit, &mut neg_relevant_mask);
            }
        }
        if let Some(fs) = extra.forced_self {
            mark_filler_atoms(
                &fs.filler,
                true,
                false,
                &atom_to_bit,
                &mut neg_relevant_mask,
            );
        }
        if let Some(wg) = extra.witness_graph {
            for (r, f) in &wg.witnesses {
                if role_idx.contains_key(r) {
                    mark_filler_atoms(f, true, false, &atom_to_bit, &mut neg_relevant_mask);
                }
            }
        }
        for &(_, ridx) in comp_ranges {
            mark_filler_atoms(
                &bg.role_ranges[ridx].1,
                true,
                false,
                &atom_to_bit,
                &mut neg_relevant_mask,
            );
        }
        for &(atom, _) in &bg.atom_caps {
            if let Some(&bit) = atom_to_bit.get(&atom) {
                neg_relevant_mask |= 1u64 << bit;
            }
        }
        // Close `neg_relevant_mask` downward under `local_subs` (`a ⊑ b`) and `local_clauses`.
        let mut neg_mask_ops = 0usize;
        let mut changed = true;
        while changed {
            changed = false;
            for &(ba, bb) in &local_subs {
                neg_mask_ops += 1;
                if neg_mask_ops.is_multiple_of(32) && hooks.poll(1) {
                    drop(sat_witness);
                    drop(lin_cons);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                if ((neg_relevant_mask >> bb) & 1 != 0) && ((neg_relevant_mask >> ba) & 1 == 0) {
                    neg_relevant_mask |= 1u64 << ba;
                    changed = true;
                }
            }
            for &(bm, hm) in &local_clauses {
                neg_mask_ops += 1;
                if neg_mask_ops.is_multiple_of(32) && hooks.poll(1) {
                    drop(sat_witness);
                    drop(lin_cons);
                    drop(regions);
                    drop(local_clauses);
                    drop(local_disj);
                    drop(local_subs);
                    drop(atom_to_bit);
                    hooks.release_to(entry_mark);
                    return QcrOutcome::Sat {
                        entailed: Vec::new(),
                        forced_overlap_disjs: Vec::new(),
                        incomplete: Some(QcrIncomplete::Stopped),
                    };
                }
                if (hm & neg_relevant_mask) != 0 && (bm & !neg_relevant_mask) != 0 {
                    neg_relevant_mask |= bm;
                    changed = true;
                }
            }
        }

        let overlap_mark = hooks.held();
        let scratch_init = na
            .saturating_mul(size_of::<u32>())
            .saturating_mul(2)
            .saturating_add(
                roles
                    .len()
                    .saturating_mul(size_of::<Ex>())
                    .saturating_mul(2),
            );
        if !hooks.take(scratch_init) {
            drop(sat_witness);
            drop(lin_cons);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }

        let mut uncovered_vars: Vec<usize> = Vec::new();
        let mut covered_vars: Vec<usize> = Vec::new();
        let mut covered_by_ex: FxHashMap<Ex, Vec<usize>> = FxHashMap::default();
        let mut covered_map_cap = 0usize;
        let mut covered_map_bytes = 0usize;
        let mut partial_by_ex: FxHashMap<Ex, Vec<usize>> = FxHashMap::default();
        let mut partial_map_cap = 0usize;
        let mut partial_map_bytes = 0usize;
        let mut pos_atoms: Vec<u32> = Vec::with_capacity(na);
        let mut eff_neg_atoms: Vec<u32> = Vec::with_capacity(na);
        let mut region_exes: Vec<Ex> = Vec::with_capacity(roles.len());
        let mut pending: Vec<Ex> = Vec::with_capacity(roles.len());
        let mut witness_uses_unchecked = false;
        let mut overlap_stopped = false;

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

        let mut neg_ops = 0usize;
        for (vi, &(rm, cm)) in regions.iter().enumerate() {
            if vi.is_multiple_of(8) && hooks.poll(1) {
                overlap_stopped = true;
                break;
            }
            pos_atoms.clear();
            eff_neg_atoms.clear();
            for (bit, &a) in atoms.iter().enumerate() {
                if (cm >> bit) & 1 != 0 {
                    pos_atoms.push(a);
                } else if (neg_relevant_mask >> bit) & 1 != 0 {
                    let bmask = 1u64 << bit;
                    // Skip `¬a` if `pos_atoms` already forces `a = 0` via disjointness or a
                    // negative propositional clause (`pos ∧ a → ⊥`).
                    let mut implied_false = false;
                    for &d in &local_disj {
                        neg_ops += 1;
                        if neg_ops.is_multiple_of(32) && hooks.poll(1) {
                            overlap_stopped = true;
                            break;
                        }
                        if (d & bmask) != 0 && (d & cm) != 0 {
                            implied_false = true;
                            break;
                        }
                    }
                    if overlap_stopped {
                        break;
                    }
                    if !implied_false {
                        for &(bm, hm) in &local_clauses {
                            neg_ops += 1;
                            if neg_ops.is_multiple_of(32) && hooks.poll(1) {
                                overlap_stopped = true;
                                break;
                            }
                            if hm == 0 && (bm & bmask) != 0 && (bm & !bmask & !cm) == 0 {
                                implied_false = true;
                                break;
                            }
                        }
                    }
                    if overlap_stopped {
                        break;
                    }
                    if !implied_false {
                        eff_neg_atoms.push(a);
                    }
                }
            }
            if overlap_stopped {
                break;
            }
            if pos_atoms.len() < 2 && eff_neg_atoms.is_empty() {
                continue;
            }
            region_exes.clear();
            let mut all_roles_covered = true;
            for (ri, &r) in roles.iter().enumerate() {
                if (rm >> ri) & 1 == 0 {
                    continue;
                }
                let mut found_ex = None;
                for (ci, (cr, sub_pos, sub_neg, ex)) in covered.iter().enumerate() {
                    if ci.is_multiple_of(32) && ci > 0 && hooks.poll(1) {
                        overlap_stopped = true;
                        break;
                    }
                    if *cr == r && sub_pos == &pos_atoms && sub_neg == &eff_neg_atoms {
                        found_ex = Some(*ex);
                        break;
                    }
                }
                if overlap_stopped {
                    break;
                }
                if let Some(ex) = found_ex {
                    if !region_exes.contains(&ex) {
                        region_exes.push(ex);
                    }
                } else {
                    all_roles_covered = false;
                }
            }
            if overlap_stopped {
                break;
            }
            if !all_roles_covered {
                let Some(old_b) = admit_vec_push(&uncovered_vars, hooks) else {
                    overlap_stopped = true;
                    break;
                };
                uncovered_vars.push(vi);
                hooks.release(old_b);
                if sat_witness[vi] > 0 {
                    witness_uses_unchecked = true;
                }
                // Record maximal covered strict subsets `(sub_pos ⊆ pos_atoms, sub_neg ⊆ eff_neg_atoms)`
                // so even an uncovered region still propagates any clashing covered subset.
                let full_len = pos_atoms.len().saturating_add(eff_neg_atoms.len());
                for (ri, &r) in roles.iter().enumerate() {
                    if (rm >> ri) & 1 == 0 {
                        continue;
                    }
                    let mut best_len = 0usize;
                    for (ci, (cr, sub_pos, sub_neg, _)) in covered.iter().enumerate() {
                        if ci.is_multiple_of(32) && ci > 0 && hooks.poll(1) {
                            overlap_stopped = true;
                            break;
                        }
                        let slen = sub_pos.len().saturating_add(sub_neg.len());
                        if *cr == r
                            && (sub_pos.len() >= 2 || !sub_neg.is_empty())
                            && slen < full_len
                            && is_sorted_subset(sub_pos, &pos_atoms)
                            && is_sorted_subset(sub_neg, &eff_neg_atoms)
                        {
                            best_len = best_len.max(slen);
                        }
                    }
                    if overlap_stopped {
                        break;
                    }
                    if best_len == 0 {
                        continue;
                    }
                    for (ci, (cr, sub_pos, sub_neg, ex)) in covered.iter().enumerate() {
                        if ci.is_multiple_of(32) && ci > 0 && hooks.poll(1) {
                            overlap_stopped = true;
                            break;
                        }
                        let slen = sub_pos.len().saturating_add(sub_neg.len());
                        if *cr == r
                            && slen == best_len
                            && (sub_pos.len() >= 2 || !sub_neg.is_empty())
                            && is_sorted_subset(sub_pos, &pos_atoms)
                            && is_sorted_subset(sub_neg, &eff_neg_atoms)
                            && extra.already_active_ex.is_none_or(|act| !act.contains(ex))
                        {
                            if let Some(entry) = partial_by_ex.get_mut(ex) {
                                if !entry.contains(&vi) {
                                    let Some(old_b) = admit_vec_push(entry, hooks) else {
                                        overlap_stopped = true;
                                        break;
                                    };
                                    entry.push(vi);
                                    hooks.release(old_b);
                                }
                            } else {
                                let Some(old_m) = admit_map_grow::<Ex, Vec<usize>>(
                                    partial_by_ex.len(),
                                    &mut partial_map_cap,
                                    &mut partial_map_bytes,
                                    hooks,
                                ) else {
                                    overlap_stopped = true;
                                    break;
                                };
                                let mut v = Vec::new();
                                let Some(old_v) = admit_vec_push(&v, hooks) else {
                                    hooks.release(old_m);
                                    overlap_stopped = true;
                                    break;
                                };
                                v.push(vi);
                                hooks.release(old_v);
                                partial_by_ex.insert(*ex, v);
                                hooks.release(old_m);
                            }
                        }
                    }
                    if overlap_stopped {
                        break;
                    }
                }
                if overlap_stopped {
                    break;
                }
            } else {
                pending.clear();
                for &ex in &region_exes {
                    if extra.already_active_ex.is_none_or(|act| !act.contains(&ex)) {
                        pending.push(ex);
                    }
                }
                if !pending.is_empty() {
                    let Some(old_b) = admit_vec_push(&covered_vars, hooks) else {
                        overlap_stopped = true;
                        break;
                    };
                    covered_vars.push(vi);
                    hooks.release(old_b);
                    for &ex in &pending {
                        if let Some(entry) = covered_by_ex.get_mut(&ex) {
                            let Some(old_v) = admit_vec_push(entry, hooks) else {
                                overlap_stopped = true;
                                break;
                            };
                            entry.push(vi);
                            hooks.release(old_v);
                        } else {
                            let Some(old_m) = admit_map_grow::<Ex, Vec<usize>>(
                                covered_by_ex.len(),
                                &mut covered_map_cap,
                                &mut covered_map_bytes,
                                hooks,
                            ) else {
                                overlap_stopped = true;
                                break;
                            };
                            let mut v = Vec::new();
                            let Some(old_v) = admit_vec_push(&v, hooks) else {
                                hooks.release(old_m);
                                overlap_stopped = true;
                                break;
                            };
                            v.push(vi);
                            hooks.release(old_v);
                            covered_by_ex.insert(ex, v);
                            hooks.release(old_m);
                        }
                    }
                    if overlap_stopped {
                        break;
                    }
                    if sat_witness[vi] > 0 {
                        witness_uses_unchecked = true;
                    }
                }
            }
        }

        drop(pending);
        drop(region_exes);
        drop(eff_neg_atoms);
        drop(pos_atoms);

        if overlap_stopped {
            drop(partial_by_ex);
            drop(covered_by_ex);
            drop(covered_vars);
            drop(uncovered_vars);
            drop(forced_overlap_disjs);
            drop(sat_witness);
            drop(lin_cons);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }

        if witness_uses_unchecked {
            enum ZeroTest {
                Sat,
                Unsat,
                Budget,
                Stopped,
            }
            let test_zero_vars = |zero_vars: &[usize], hooks: &mut HookTracker<'_>| -> ZeroTest {
                if zero_vars.is_empty() {
                    return ZeroTest::Sat;
                }
                let mark = hooks.held();
                let check_bytes = lin_cons_bytes(&lin_cons)
                    .saturating_add(size_of::<LinConstraint>())
                    .saturating_add(zero_vars.len().saturating_mul(size_of::<(usize, i64)>()));
                if !hooks.take(check_bytes) {
                    return ZeroTest::Stopped;
                }
                let mut check = Vec::with_capacity(lin_cons.len() + 1);
                check.extend(lin_cons.iter().cloned());
                check.push(LinConstraint::unit_sum(zero_vars, Sense::Eq, 0));
                let res = match solve_ilp_tracked(nvars, &check, budget, hooks) {
                    IlpStatus::Sat(w) => {
                        drop(w);
                        ZeroTest::Sat
                    }
                    IlpStatus::Unsat => ZeroTest::Unsat,
                    IlpStatus::Budget => ZeroTest::Budget,
                    IlpStatus::Stopped => ZeroTest::Stopped,
                };
                drop(check);
                hooks.release_to(mark);
                res
            };

            let all_cap = covered_vars.len().saturating_add(uncovered_vars.len());
            let all_bytes = all_cap.saturating_mul(size_of::<usize>());
            if all_bytes > 0 && !hooks.take(all_bytes) {
                overlap_stopped = true;
            } else {
                let mut all_unchecked = Vec::with_capacity(all_cap);
                all_unchecked.extend_from_slice(&covered_vars);
                all_unchecked.extend_from_slice(&uncovered_vars);
                all_unchecked.sort_unstable();
                all_unchecked.dedup();
                let all_res = test_zero_vars(&all_unchecked, hooks);
                drop(all_unchecked);
                hooks.release(all_bytes);

                match all_res {
                    ZeroTest::Sat => {
                        // A feasible integer model avoids every unchecked overlap region.
                    }
                    ZeroTest::Stopped => {
                        overlap_stopped = true;
                    }
                    ZeroTest::Budget => {
                        local_incomplete =
                            QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Budget));
                    }
                    ZeroTest::Unsat => {
                        let mut must_emit_covered = false;
                        let mut uncovered_unavoidable = false;
                        if uncovered_vars.is_empty() {
                            must_emit_covered = true;
                        } else {
                            match test_zero_vars(&uncovered_vars, hooks) {
                                ZeroTest::Stopped => {
                                    overlap_stopped = true;
                                }
                                ZeroTest::Unsat => {
                                    uncovered_unavoidable = true;
                                    local_incomplete = QcrIncomplete::merge(
                                        local_incomplete,
                                        Some(QcrIncomplete::Budget),
                                    );
                                }
                                ZeroTest::Budget => {
                                    local_incomplete = QcrIncomplete::merge(
                                        local_incomplete,
                                        Some(QcrIncomplete::Budget),
                                    );
                                }
                                ZeroTest::Sat => match test_zero_vars(&covered_vars, hooks) {
                                    ZeroTest::Stopped => {
                                        overlap_stopped = true;
                                    }
                                    ZeroTest::Unsat => {
                                        must_emit_covered = true;
                                    }
                                    ZeroTest::Sat | ZeroTest::Budget => {
                                        local_incomplete = QcrIncomplete::merge(
                                            local_incomplete,
                                            Some(QcrIncomplete::Budget),
                                        );
                                    }
                                },
                            }
                        }

                        if !overlap_stopped && uncovered_unavoidable && !partial_by_ex.is_empty() {
                            let pg_bytes =
                                partial_by_ex
                                    .len()
                                    .saturating_mul(size_of::<(Ex, Vec<usize>)>());
                            if !hooks.take(pg_bytes) {
                                overlap_stopped = true;
                            } else {
                                let mut pgroups: Vec<(Ex, Vec<usize>)> =
                                    Vec::with_capacity(partial_by_ex.len());
                                pgroups.extend(partial_by_ex.drain());
                                pgroups.sort_unstable_by_key(|&(ex, _)| ex);
                                const MAX_PARTIAL_CHECK: usize = 16;
                                if pgroups.len() <= MAX_PARTIAL_CHECK {
                                    let mut any_unit = false;
                                    for (ex, vs) in &pgroups {
                                        if hooks.poll(1) {
                                            overlap_stopped = true;
                                            break;
                                        }
                                        let cov_len = covered_by_ex.get(ex).map_or(0, Vec::len);
                                        let af_cap = vs.len().saturating_add(cov_len);
                                        let af_b = af_cap.saturating_mul(size_of::<usize>());
                                        if af_b > 0 && !hooks.take(af_b) {
                                            overlap_stopped = true;
                                            break;
                                        }
                                        let mut all_for_ex = Vec::with_capacity(af_cap);
                                        all_for_ex.extend_from_slice(vs);
                                        if let Some(cov_vs) = covered_by_ex.get(ex) {
                                            all_for_ex.extend_from_slice(cov_vs);
                                            all_for_ex.sort_unstable();
                                            all_for_ex.dedup();
                                        }
                                        let r = test_zero_vars(&all_for_ex, hooks);
                                        drop(all_for_ex);
                                        hooks.release(af_b);
                                        match r {
                                            ZeroTest::Unsat => {
                                                let Some(old_o) =
                                                    admit_vec_push(&forced_overlap_disjs, hooks)
                                                else {
                                                    overlap_stopped = true;
                                                    break;
                                                };
                                                let unit_b = size_of::<Ex>();
                                                if !hooks.take(unit_b) {
                                                    hooks.release(old_o);
                                                    overlap_stopped = true;
                                                    break;
                                                }
                                                let unit = vec![*ex];
                                                forced_overlap_disjs.push(unit);
                                                hooks.release(old_o);
                                                any_unit = true;
                                            }
                                            ZeroTest::Stopped => {
                                                overlap_stopped = true;
                                                break;
                                            }
                                            ZeroTest::Sat | ZeroTest::Budget => {}
                                        }
                                    }
                                    if !overlap_stopped && !any_unit {
                                        let mut all_pvars_cap = 0usize;
                                        for (ex, vs) in &pgroups {
                                            all_pvars_cap = all_pvars_cap
                                                .saturating_add(vs.len())
                                                .saturating_add(
                                                    covered_by_ex.get(ex).map_or(0, Vec::len),
                                                );
                                        }
                                        let ap_b = all_pvars_cap.saturating_mul(size_of::<usize>());
                                        if ap_b > 0 && !hooks.take(ap_b) {
                                            overlap_stopped = true;
                                        } else {
                                            let mut all_pvars = Vec::with_capacity(all_pvars_cap);
                                            for (ex, vs) in &pgroups {
                                                all_pvars.extend_from_slice(vs);
                                                if let Some(cov_vs) = covered_by_ex.get(ex) {
                                                    all_pvars.extend_from_slice(cov_vs);
                                                }
                                            }
                                            all_pvars.sort_unstable();
                                            all_pvars.dedup();
                                            let r = test_zero_vars(&all_pvars, hooks);
                                            drop(all_pvars);
                                            hooks.release(ap_b);
                                            match r {
                                                ZeroTest::Stopped => {
                                                    overlap_stopped = true;
                                                }
                                                ZeroTest::Unsat => {
                                                    let d_b = pgroups
                                                        .len()
                                                        .saturating_mul(size_of::<Ex>());
                                                    if let Some(old_o) =
                                                        admit_vec_push(&forced_overlap_disjs, hooks)
                                                    {
                                                        if d_b > 0 && !hooks.take(d_b) {
                                                            hooks.release(old_o);
                                                            overlap_stopped = true;
                                                        } else {
                                                            let mut disj =
                                                                Vec::with_capacity(pgroups.len());
                                                            for &(ex, _) in &pgroups {
                                                                disj.push(ex);
                                                            }
                                                            if !disj.is_empty() {
                                                                forced_overlap_disjs.push(disj);
                                                            }
                                                            hooks.release(old_o);
                                                        }
                                                    } else {
                                                        overlap_stopped = true;
                                                    }
                                                }
                                                ZeroTest::Sat | ZeroTest::Budget => {}
                                            }
                                        }
                                    }
                                }
                                drop(pgroups);
                                hooks.release(pg_bytes);
                            }
                        }

                        if !overlap_stopped && must_emit_covered && !covered_by_ex.is_empty() {
                            let g_bytes =
                                covered_by_ex
                                    .len()
                                    .saturating_mul(size_of::<(Ex, Vec<usize>)>());
                            if !hooks.take(g_bytes) {
                                overlap_stopped = true;
                            } else {
                                let mut groups: Vec<(Ex, Vec<usize>)> =
                                    Vec::with_capacity(covered_by_ex.len());
                                groups.extend(covered_by_ex.drain());
                                groups.sort_unstable_by_key(|&(ex, _)| ex);
                                const MAX_OVERLAP_DISJ: usize = 16;
                                if groups.len() > MAX_OVERLAP_DISJ {
                                    local_incomplete = QcrIncomplete::merge(
                                        local_incomplete,
                                        Some(QcrIncomplete::Budget),
                                    );
                                } else {
                                    // Shrink `groups` by greedy deletion so unreachable
                                    // satisfiable overlaps never weaken the forced disjunction.
                                    let mut idx = 0;
                                    while idx < groups.len() && groups.len() > 1 {
                                        if hooks.poll(1) {
                                            overlap_stopped = true;
                                            break;
                                        }
                                        let rem_cap: usize = groups
                                            .iter()
                                            .enumerate()
                                            .filter(|&(j, _)| j != idx)
                                            .map(|(_, (_, vs))| vs.len())
                                            .sum();
                                        let rem_b = rem_cap.saturating_mul(size_of::<usize>());
                                        if rem_b > 0 && !hooks.take(rem_b) {
                                            overlap_stopped = true;
                                            break;
                                        }
                                        let mut rem_vars: Vec<usize> = Vec::with_capacity(rem_cap);
                                        for (j, (_, vs)) in groups.iter().enumerate() {
                                            if j != idx {
                                                rem_vars.extend_from_slice(vs);
                                            }
                                        }
                                        rem_vars.sort_unstable();
                                        rem_vars.dedup();
                                        let r = test_zero_vars(&rem_vars, hooks);
                                        drop(rem_vars);
                                        hooks.release(rem_b);
                                        match r {
                                            ZeroTest::Unsat => {
                                                groups.remove(idx);
                                            }
                                            ZeroTest::Stopped => {
                                                overlap_stopped = true;
                                                break;
                                            }
                                            ZeroTest::Sat | ZeroTest::Budget => {
                                                idx += 1;
                                            }
                                        }
                                    }
                                    if !overlap_stopped && !groups.is_empty() {
                                        let d_b = groups.len().saturating_mul(size_of::<Ex>());
                                        if let Some(old_o) =
                                            admit_vec_push(&forced_overlap_disjs, hooks)
                                        {
                                            if d_b > 0 && !hooks.take(d_b) {
                                                hooks.release(old_o);
                                                overlap_stopped = true;
                                            } else {
                                                let mut disj = Vec::with_capacity(groups.len());
                                                for &(ex, _) in &groups {
                                                    disj.push(ex);
                                                }
                                                forced_overlap_disjs.push(disj);
                                                hooks.release(old_o);
                                            }
                                        } else {
                                            overlap_stopped = true;
                                        }
                                    }
                                }
                                drop(groups);
                                hooks.release(g_bytes);
                            }
                        }
                    }
                }
            }
        }

        drop(partial_by_ex);
        drop(covered_by_ex);
        drop(covered_vars);
        drop(uncovered_vars);
        if overlap_stopped {
            drop(forced_overlap_disjs);
            drop(sat_witness);
            drop(lin_cons);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs: Vec::new(),
                incomplete: Some(QcrIncomplete::Stopped),
            };
        }
        forced_disjs_bytes = forced_overlap_disjs
            .capacity()
            .saturating_mul(size_of::<Vec<Ex>>())
            .saturating_add(
                forced_overlap_disjs
                    .iter()
                    .map(|v| v.capacity().saturating_mul(size_of::<Ex>()))
                    .sum::<usize>(),
            );
        hooks.release_to(overlap_mark.saturating_add(forced_disjs_bytes));
    }
    let _ = forced_disjs_bytes;

    // 2. If there are no queries to evaluate, drop all locals BEFORE releasing credit,
    // retaining only `forced_overlap_disjs` bytes on `hooks`.
    if queries.is_empty() {
        let out = QcrOutcome::Sat {
            entailed: Vec::new(),
            forced_overlap_disjs,
            incomplete: local_incomplete,
        };
        let out_bytes = qcr_outcome_bytes(&out);
        drop(sat_witness);
        drop(lin_cons);
        drop(regions);
        drop(local_clauses);
        drop(local_disj);
        drop(local_subs);
        drop(atom_to_bit);
        hooks.release_to(entry_mark.saturating_add(out_bytes));
        return out;
    }

    // Build a single Phase I simplex tableau once and reuse it for all LP min/max queries.
    let tab_mark = hooks.held();
    let tab = match SimplexTableau::phase_one(nvars, &lin_cons, budget.max_pivots, hooks) {
        Ok(t) => t,
        Err(LpStatus::Infeasible) => {
            drop(forced_overlap_disjs);
            drop(sat_witness);
            drop(lin_cons);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark);
            return QcrOutcome::Unsat;
        }
        Err(LpStatus::Stopped) => {
            let out = QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs,
                incomplete: Some(QcrIncomplete::Stopped),
            };
            let out_bytes = qcr_outcome_bytes(&out);
            drop(sat_witness);
            drop(lin_cons);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark.saturating_add(out_bytes));
            return out;
        }
        Err(LpStatus::Budget | LpStatus::Optimal(_) | LpStatus::Unbounded) => {
            let out = QcrOutcome::Sat {
                entailed: Vec::new(),
                forced_overlap_disjs,
                incomplete: Some(QcrIncomplete::Budget),
            };
            let out_bytes = qcr_outcome_bytes(&out);
            drop(sat_witness);
            drop(lin_cons);
            drop(regions);
            drop(local_clauses);
            drop(local_disj);
            drop(local_subs);
            drop(atom_to_bit);
            hooks.release_to(entry_mark.saturating_add(out_bytes));
            return out;
        }
    };

    let mut entailed: Vec<usize> = Vec::new();
    // Memoize `(is_at_least, vars, target) -> QueryProof` across queries in this component,
    // admitting every cached key and table growth through `hooks`.
    let mut proof_cache: FxHashMap<(bool, Vec<usize>, u128), QueryProof> = FxHashMap::default();
    let mut proof_cache_cap = 0usize;
    let mut proof_cache_bytes = 0usize;
    let insert_proof = |cache: &mut FxHashMap<(bool, Vec<usize>, u128), QueryProof>,
                        cap: &mut usize,
                        table_bytes: &mut usize,
                        key: (bool, Vec<usize>, u128),
                        val: QueryProof,
                        hooks: &mut HookTracker<'_>|
     -> bool {
        let key_bytes = key.1.capacity().saturating_mul(size_of::<usize>());
        let Some(old_m) = admit_map_grow::<(bool, Vec<usize>, u128), QueryProof>(
            cache.len(),
            cap,
            table_bytes,
            hooks,
        ) else {
            drop(key);
            hooks.release(key_bytes);
            return false;
        };
        cache.insert(key, val);
        hooks.release(old_m);
        true
    };

    for &(qi, q) in queries {
        if hooks.poll(1) {
            local_incomplete = QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Stopped));
            break;
        }
        let Some(vars) = matching_vars(q.role(), q.filler(), hooks) else {
            local_incomplete = QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Stopped));
            break;
        };
        let vars_cap_b = vars.capacity().saturating_mul(size_of::<usize>());
        let proof = match *q {
            CardQuery::AtLeast { n: 0, .. } => QueryProof::Entailed,
            CardQuery::AtLeast { n, .. } => {
                let target = u128::from(n);
                let clone_b = vars.len().saturating_mul(size_of::<usize>());
                if clone_b > 0 && !hooks.take(clone_b) {
                    QueryProof::Incomplete(QcrIncomplete::Stopped)
                } else {
                    let key = (true, vars.clone(), target);
                    if let Some(&cached) = proof_cache.get(&key) {
                        drop(key);
                        hooks.release(clone_b);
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
                        if !insert_proof(
                            &mut proof_cache,
                            &mut proof_cache_cap,
                            &mut proof_cache_bytes,
                            key,
                            p,
                            hooks,
                        ) {
                            QueryProof::Incomplete(QcrIncomplete::Stopped)
                        } else {
                            p
                        }
                    }
                }
            }
            CardQuery::AtMost { n, .. } => {
                let target = u128::from(n);
                let clone_b = vars.len().saturating_mul(size_of::<usize>());
                if clone_b > 0 && !hooks.take(clone_b) {
                    QueryProof::Incomplete(QcrIncomplete::Stopped)
                } else {
                    let key = (false, vars.clone(), target);
                    if let Some(&cached) = proof_cache.get(&key) {
                        drop(key);
                        hooks.release(clone_b);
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
                            &mut proof_cache_bytes,
                            key,
                            p,
                            hooks,
                        ) {
                            QueryProof::Incomplete(QcrIncomplete::Stopped)
                        } else {
                            p
                        }
                    }
                }
            }
            CardQuery::Exact { n, .. } => {
                let target = u128::from(n);
                let clone_b = vars.len().saturating_mul(size_of::<usize>());
                let lb_proof = if clone_b > 0 && !hooks.take(clone_b) {
                    QueryProof::Incomplete(QcrIncomplete::Stopped)
                } else {
                    let lb_key = (true, vars.clone(), target);
                    if let Some(&cached) = proof_cache.get(&lb_key) {
                        drop(lb_key);
                        hooks.release(clone_b);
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
                        if !insert_proof(
                            &mut proof_cache,
                            &mut proof_cache_cap,
                            &mut proof_cache_bytes,
                            lb_key,
                            p,
                            hooks,
                        ) {
                            QueryProof::Incomplete(QcrIncomplete::Stopped)
                        } else {
                            p
                        }
                    }
                };
                match lb_proof {
                    QueryProof::NotEntailed => QueryProof::NotEntailed,
                    QueryProof::Incomplete(QcrIncomplete::Stopped) => {
                        QueryProof::Incomplete(QcrIncomplete::Stopped)
                    }
                    QueryProof::Entailed | QueryProof::Incomplete(QcrIncomplete::Budget) => {
                        let ub_proof = if clone_b > 0 && !hooks.take(clone_b) {
                            QueryProof::Incomplete(QcrIncomplete::Stopped)
                        } else {
                            let ub_key = (false, vars.clone(), target);
                            if let Some(&cached) = proof_cache.get(&ub_key) {
                                drop(ub_key);
                                hooks.release(clone_b);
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
                                    &mut proof_cache_bytes,
                                    ub_key,
                                    p,
                                    hooks,
                                ) {
                                    QueryProof::Incomplete(QcrIncomplete::Stopped)
                                } else {
                                    p
                                }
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
        drop(vars);
        hooks.release(vars_cap_b);
        match proof {
            QueryProof::Entailed => {
                let Some(old_b) = admit_vec_push(&entailed, hooks) else {
                    local_incomplete =
                        QcrIncomplete::merge(local_incomplete, Some(QcrIncomplete::Stopped));
                    break;
                };
                entailed.push(qi);
                hooks.release(old_b);
            }
            QueryProof::NotEntailed => {}
            QueryProof::Incomplete(reason) => {
                local_incomplete = QcrIncomplete::merge(local_incomplete, Some(reason));
                if reason == QcrIncomplete::Stopped {
                    break;
                }
            }
        }
    }

    let out = QcrOutcome::Sat {
        entailed,
        forced_overlap_disjs,
        incomplete: local_incomplete,
    };
    let out_bytes = qcr_outcome_bytes(&out);
    let _ = tab_mark;
    drop(proof_cache);
    drop(tab);
    drop(sat_witness);
    drop(lin_cons);
    drop(regions);
    drop(local_clauses);
    drop(local_disj);
    drop(local_subs);
    drop(atom_to_bit);
    hooks.release_to(entry_mark.saturating_add(out_bytes));
    out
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
    /// Pre-interned signed filler-cube existentials `(role, pos_atoms, neg_atoms, exist_ex)`
    /// (positive subsets, TBox conjunctions, and signed cubes with negated atoms) so that when
    /// LP/ILP requires a region, saturation emits `exist_ex` to verify its satisfiability.
    pub(crate) subset_exists: Vec<SignedOverlap>,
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
            .saturating_add(
                self.subset_exists
                    .capacity()
                    .saturating_mul(size_of::<SignedOverlap>()),
            );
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
        for (_, pos, neg, _) in &self.subset_exists {
            tick(1)?;
            total = total
                .saturating_add(pos.capacity().saturating_mul(size_of::<u32>()))
                .saturating_add(neg.capacity().saturating_mul(size_of::<u32>()));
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
                .map(|(_, pos, neg, _)| {
                    size_of::<SignedOverlap>() + (pos.len() + neg.len()) * size_of::<u32>()
                })
                .sum::<usize>()
    }
}

/// A slot of a set of two that holds no tagged expression: the top or the bottom class.
const NO_MEMBER: u32 = u32::MAX;

/// The disjoint sets of the expressions, kept by their members.
///
/// A *member* is an expression that a disjoint set, a bottom-reaching binary conjunction
/// or a binary negative clause names in one of its slots. An expression is in the slot
/// of every member at or above it by told subsumptions and conjunction projections, and
/// two expressions in different slots of one set are disjoint.
///
/// The index keeps the members above each expression, and for each member what its sets
/// say. A set of two slots says only that its two members are disjoint, so a member
/// keeps the members it is paired with, once each. A set of more slots keeps its
/// memberships `(set, slot)`. A list of memberships for each expression would repeat
/// the sets of a member under every expression below it: a member of `k` sets of two
/// slots above `k` expressions takes `k²` entries there and `2k` here.
#[derive(Default)]
pub(crate) struct DisjTags {
    /// the ids of the members at or above each expression, ascending
    above: FxHashMap<Ex, Vec<u32>>,
    /// the members that each member shares a set of two slots with, ascending and once
    /// each; a member in both slots of a set is its own partner
    partners: Vec<Vec<u32>>,
    /// how many sets of two slots name each member
    narrow_sets: Vec<u32>,
    /// the memberships `(set, slot)` of each member in the sets of more than two
    /// slots, ascending
    wide: Vec<Vec<(u32, u32)>>,
}

impl DisjTags {
    /// Whether some member is at or above `e`.
    pub(crate) fn contains_key(&self, e: &Ex) -> bool {
        self.above.contains_key(e)
    }

    /// The expressions with a member at or above them.
    pub(crate) fn len(&self) -> usize {
        self.above.len()
    }

    /// The ids of the members at or above `e`, ascending.
    pub(crate) fn members_above(&self, e: Ex) -> &[u32] {
        self.above.get(&e).map_or(&[], Vec::as_slice)
    }

    /// The members that member `m` shares a set of two slots with, ascending.
    pub(crate) fn partners(&self, m: u32) -> &[u32] {
        self.partners.get(m as usize).map_or(&[], Vec::as_slice)
    }

    /// The memberships `(set, slot)` of member `m` in the sets of more than two slots.
    pub(crate) fn wide(&self, m: u32) -> &[(u32, u32)] {
        self.wide.get(m as usize).map_or(&[], Vec::as_slice)
    }

    /// How many sets name one of the distinct members `ms`, counted up to two.
    #[cfg(test)]
    pub(crate) fn sets_up_to_two(&self, ms: &[u32]) -> u32 {
        self.sets_up_to_two_polled(ms, || true).unwrap()
    }

    pub(crate) fn sets_up_to_two_polled(
        &self,
        ms: &[u32],
        mut step: impl FnMut() -> bool,
    ) -> Option<u32> {
        // the sets of two slots, each counted at every member of it that is among `ms`
        let mut narrow = 0u32;
        let mut named: [u32; 2] = [NO_MEMBER; 2];
        // the one set of more slots seen so far
        let mut wide: Option<u32> = None;
        for &m in ms {
            step().then_some(())?;
            let n = self.narrow_sets.get(m as usize).copied().unwrap_or(0);
            if n > 0 {
                if narrow < 2 {
                    named[narrow as usize] = m;
                }
                narrow = narrow.saturating_add(n);
            }
            let list = self.wide(m);
            if let (Some(lo), Some(hi)) = (list.first(), list.last()) {
                // the list is ascending, so its ends bound its sets
                let one = *wide.get_or_insert(lo.0);
                if lo.0 != one || hi.0 != one {
                    return Some(2);
                }
            }
        }
        // Two members that one set each names are in the two slots of one set exactly
        // when each is the other's partner. A member that two sets name, and any three
        // namings, take two sets.
        let narrow = match narrow {
            0 | 1 => narrow,
            2 if named[1] != NO_MEMBER && self.partners(named[0]) == [named[1]] => 1,
            _ => 2,
        };
        Some((narrow + u32::from(wide.is_some())).min(2))
    }

    /// Makes `e` a new member of one set of more than two slots, for a test.
    #[cfg(test)]
    pub(crate) fn insert_single(&mut self, e: Ex, set: u32, slot: u32) {
        let id = self.wide.len() as u32;
        self.wide.push(vec![(set, slot)]);
        self.partners.push(Vec::new());
        self.narrow_sets.push(0);
        self.above.entry(e).or_default().push(id);
    }

    fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        let mut total = hash_table_bytes(self.above.capacity(), size_of::<(Ex, Vec<u32>)>())
            .saturating_add(
                self.partners
                    .capacity()
                    .saturating_mul(size_of::<Vec<u32>>()),
            )
            .saturating_add(self.narrow_sets.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(
                self.wide
                    .capacity()
                    .saturating_mul(size_of::<Vec<(u32, u32)>>()),
            );
        for v in self.above.values() {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<u32>()));
        }
        for v in &self.partners {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<u32>()));
        }
        for v in &self.wide {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<(u32, u32)>()));
        }
        Ok(total)
    }

    fn logical_bytes(&self) -> usize {
        self.above
            .values()
            .map(|v| size_of::<(Ex, Vec<u32>)>() + v.len() * size_of::<u32>())
            .sum::<usize>()
            + self
                .partners
                .iter()
                .map(|v| size_of::<Vec<u32>>() + v.len() * size_of::<u32>())
                .sum::<usize>()
            + self.narrow_sets.len() * size_of::<u32>()
            + self
                .wide
                .iter()
                .map(|v| size_of::<Vec<(u32, u32)>>() + v.len() * size_of::<(u32, u32)>())
                .sum::<usize>()
    }

    fn equals_poll<E>(
        &self,
        other: &Self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<bool, E> {
        if self.above.len() != other.above.len()
            || self.partners.len() != other.partners.len()
            || self.wide.len() != other.wide.len()
        {
            return Ok(false);
        }
        for (k, av) in &self.above {
            tick(1)?;
            let Some(bv) = other.above.get(k) else {
                return Ok(false);
            };
            if !slice_eq_poll(av, bv, tick)? {
                return Ok(false);
            }
        }
        for (av, bv) in self.partners.iter().zip(&other.partners) {
            tick(1)?;
            if !slice_eq_poll(av, bv, tick)? {
                return Ok(false);
            }
        }
        for (av, bv) in self.wide.iter().zip(&other.wide) {
            tick(1)?;
            if !slice_eq_poll(av, bv, tick)? {
                return Ok(false);
            }
        }
        slice_eq_poll(&self.narrow_sets, &other.narrow_sets, tick)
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
    pub(crate) subset_exists: Vec<SignedOverlap>,
    pub(crate) ex_to_atom: FxHashMap<Ex, u32>,
    /// Projected filler constraints for ordinary existential fillers `f` not in `ex_to_atom`.
    pub(crate) exist_filler: FxHashMap<Ex, FillerExpr>,
    /// Tracked atoms known disjoint from an `Ex` (for self-neighbors and rooted constants).
    pub(crate) disjoint_with_atom: FxHashMap<Ex, Vec<u32>>,
    /// Disjoint-set memberships `(set_id, member_slot)` reachable from each `Ex` via told
    /// subsumptions and conjunction projections, preserving proven pairwise distinctness
    /// between untracked existential fillers and `DifferentIndividuals` nominals.
    pub(crate) filler_disj_tags: DisjTags,
    pub(crate) bg: QcrBackground,
    /// Set of roles participating in premises/targets, closed BOTH upward (superroles)
    /// and downward (subroles).
    pub(crate) tracked_roles: FxHashSet<Role>,
}

const POLL_EQ_SPAN: usize = 64;

fn slice_eq_poll<T: PartialEq, E>(
    a: &[T],
    b: &[T],
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (ca, cb) in a.chunks(POLL_EQ_SPAN).zip(b.chunks(POLL_EQ_SPAN)) {
        tick(ca.len())?;
        if ca != cb {
            return Ok(false);
        }
    }
    Ok(true)
}

fn filler_eq_poll<E>(
    a: &FillerExpr,
    b: &FillerExpr,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    tick(1)?;
    match (a, b) {
        (FillerExpr::Top, FillerExpr::Top) | (FillerExpr::Bot, FillerExpr::Bot) => Ok(true),
        (FillerExpr::Atom(x), FillerExpr::Atom(y)) => Ok(x == y),
        (FillerExpr::Not(x), FillerExpr::Not(y)) => filler_eq_poll(x, y, tick),
        (FillerExpr::And(xs), FillerExpr::And(ys)) | (FillerExpr::Or(xs), FillerExpr::Or(ys)) => {
            if xs.len() != ys.len() {
                return Ok(false);
            }
            for (x, y) in xs.iter().zip(ys.iter()) {
                if !filler_eq_poll(x, y, tick)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn card_query_eq_poll<E>(
    a: &CardQuery,
    b: &CardQuery,
    tick: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    match (a, b) {
        (
            CardQuery::AtLeast {
                role: ar,
                filler: af,
                n: an,
            },
            CardQuery::AtLeast {
                role: br,
                filler: bf,
                n: bn,
            },
        )
        | (
            CardQuery::AtMost {
                role: ar,
                filler: af,
                n: an,
            },
            CardQuery::AtMost {
                role: br,
                filler: bf,
                n: bn,
            },
        )
        | (
            CardQuery::Exact {
                role: ar,
                filler: af,
                n: an,
            },
            CardQuery::Exact {
                role: br,
                filler: bf,
                n: bn,
            },
        ) => Ok(ar == br && an == bn && filler_eq_poll(af, bf, tick)?),
        _ => Ok(false),
    }
}

impl CardIx {
    pub(crate) fn is_empty(&self) -> bool {
        self.premises.is_empty()
    }

    /// Builds `CardIx` from normalized `CardAx` plus closed role hierarchy, disjointness,
    /// ranges, and TBox subsumption/disjointness/clause background, polling `tick` and
    /// admitting transient and retained allocations BEFORE they grow through `admit`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_admitted<E>(
        card: &CardAx,
        role_supers: &[Vec<Role>],
        role_disjoint: &RoleDisjointIndex,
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

        // Project declared role disjointness groups onto the tracked superrole closure,
        // keeping multiplicity and dropping groups with `< 2` surviving positions.
        let mut rdis: Vec<RoleDisjointGroup> = Vec::new();
        for group in role_disjoint.groups() {
            tick(1 + group.len())?;
            let mut surviving = 0usize;
            let mut positions = 0usize;
            for &(r, rep) in group {
                if tracked_roles.contains(&r) {
                    surviving += 1;
                    positions += if rep { 2 } else { 1 };
                }
            }
            if positions < 2 {
                continue;
            }
            let inner_bytes = surviving.saturating_mul(size_of::<(Role, bool)>());
            let outer_grow = if rdis.len() == rdis.capacity() {
                rdis.capacity()
                    .saturating_mul(2)
                    .max(4)
                    .saturating_mul(size_of::<RoleDisjointGroup>())
            } else {
                0
            };
            take_scratch(inner_bytes.saturating_add(outer_grow), admit)?;
            let mut kept: RoleDisjointGroup = Vec::with_capacity(surviving);
            for &(r, rep) in group {
                if tracked_roles.contains(&r) {
                    kept.push((r, rep));
                }
            }
            rdis.push(kept);
        }
        if rdis.len() > 1 {
            super::dl_rules::sort_polled(&mut rdis, tick)?;
            rdis.dedup();
        }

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
        let filler_disj_tags = {
            let mut next_set_id = 0u32;
            let raw_seed_cnt: usize = disjoint_sets
                .iter()
                .map(Vec::len)
                .sum::<usize>()
                .saturating_add(conj_operands.len().saturating_mul(2))
                .saturating_add(dl_clauses.len().saturating_mul(2));
            let raw_set_cnt = disjoint_sets
                .len()
                .saturating_add(conj_operands.len())
                .saturating_add(dl_clauses.len());
            // the seeds, the id of each member with its three lists and two counts, the
            // partners and the memberships, and the members of each set of two slots,
            // each made at the size admitted here
            take_scratch(
                raw_seed_cnt
                    .saturating_mul(
                        size_of::<(u32, u32, Ex)>()
                            + size_of::<Ex>()
                            + 3 * size_of::<u32>()
                            + size_of::<Vec<u32>>()
                            + size_of::<Vec<(u32, u32)>>()
                            + size_of::<(u32, u32)>(),
                    )
                    .saturating_add(hash_table_bytes(raw_seed_cnt, size_of::<(Ex, u32)>()))
                    .saturating_add(raw_set_cnt.saturating_mul(size_of::<Option<[u32; 2]>>())),
                admit,
            )?;
            // the seeds `(set, slot, expression)`, and the members of each set of two
            // slots by slot, absent for a set of another width
            let mut tag_seeds: Vec<(u32, u32, Ex)> = Vec::with_capacity(raw_seed_cnt);
            let mut pairs: Vec<Option<[u32; 2]>> = Vec::with_capacity(raw_set_cnt);
            for set in disjoint_sets {
                tick(1)?;
                let sid = next_set_id;
                next_set_id = next_set_id.saturating_add(1);
                pairs.push((set.len() == 2).then_some([NO_MEMBER; 2]));
                for (slot, &e) in set.iter().enumerate() {
                    if slot > 0 && slot.is_multiple_of(32) {
                        tick(1)?;
                    }
                    if e != top_ex && e != bottom_ex {
                        tag_seeds.push((sid, slot as u32, e));
                    }
                }
            }
            for &(c, a, b) in conj_operands {
                tick(1)?;
                if bottom_reaching.contains(&c)
                    && a != b
                    && a != top_ex
                    && b != top_ex
                    && a != bottom_ex
                    && b != bottom_ex
                {
                    let sid = next_set_id;
                    next_set_id = next_set_id.saturating_add(1);
                    pairs.push(Some([NO_MEMBER; 2]));
                    tag_seeds.push((sid, 0, a));
                    tag_seeds.push((sid, 1, b));
                }
            }
            for (body, head) in dl_clauses {
                tick(1)?;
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
                    pairs.push(Some([NO_MEMBER; 2]));
                    tag_seeds.push((sid, 0, body[0]));
                    tag_seeds.push((sid, 1, body[1]));
                }
            }
            // the members in the order of their first seed, with how many memberships
            // each has in the sets of more than two slots
            let mut member_of: FxHashMap<Ex, u32> =
                FxHashMap::with_capacity_and_hasher(tag_seeds.len(), Default::default());
            let mut members: Vec<Ex> = Vec::with_capacity(tag_seeds.len());
            let mut wide_count: Vec<u32> = Vec::with_capacity(tag_seeds.len());
            for &(sid, slot, e) in &tag_seeds {
                tick(1)?;
                let id = *member_of.entry(e).or_insert_with(|| {
                    members.push(e);
                    wide_count.push(0);
                    (members.len() - 1) as u32
                });
                match &mut pairs[sid as usize] {
                    Some(pair) => pair[slot as usize] = id,
                    None => wide_count[id as usize] += 1,
                }
            }
            // how many sets of two slots name each member, and how many partners they
            // give it before a partner is counted once
            let mut narrow_sets: Vec<u32> = vec![0; members.len()];
            let mut partner_count: Vec<u32> = vec![0; members.len()];
            for pair in pairs.iter().flatten() {
                tick(1)?;
                let [a, b] = *pair;
                for m in [a, b] {
                    if m != NO_MEMBER {
                        narrow_sets[m as usize] += 1;
                    }
                }
                if a != NO_MEMBER && b != NO_MEMBER {
                    partner_count[a as usize] += 1;
                    if a == b {
                        // one set names the member in both slots
                        narrow_sets[a as usize] -= 1;
                    } else {
                        partner_count[b as usize] += 1;
                    }
                }
            }
            let mut partners: Vec<Vec<u32>> = Vec::with_capacity(members.len());
            let mut wide: Vec<Vec<(u32, u32)>> = Vec::with_capacity(members.len());
            for (&np, &nw) in partner_count.iter().zip(&wide_count) {
                tick(1)?;
                partners.push(Vec::with_capacity(np as usize));
                wide.push(Vec::with_capacity(nw as usize));
            }
            for pair in pairs.iter().flatten() {
                tick(1)?;
                let [a, b] = *pair;
                if a != NO_MEMBER && b != NO_MEMBER {
                    partners[a as usize].push(b);
                    if a != b {
                        partners[b as usize].push(a);
                    }
                }
            }
            for list in &mut partners {
                super::dl_rules::sort_polled(list, tick)?;
                list.dedup();
            }
            // The seeds ascend by set and slot, so the memberships of a member do too.
            for &(sid, slot, e) in &tag_seeds {
                tick(1)?;
                if pairs[sid as usize].is_none() {
                    wide[member_of[&e] as usize].push((sid, slot));
                }
            }
            drop(tag_seeds);
            drop(member_of);
            drop(wide_count);
            drop(partner_count);
            drop(pairs);
            // Each member goes down the told subsumptions and the projections once, and
            // every expression it reaches keeps its id. `visited` holds the member that
            // reached an expression last, so one map serves every member.
            let mut above: FxHashMap<Ex, Vec<u32>> = FxHashMap::default();
            let mut visited: FxHashMap<Ex, u32> = FxHashMap::default();
            let mut stack: Vec<Ex> = Vec::new();
            for (id, &seed_ex) in members.iter().enumerate() {
                let id = id as u32;
                if visited.len() == visited.capacity() {
                    let grown = visited.capacity().saturating_mul(2).max(4);
                    take_scratch(hash_table_bytes(grown, size_of::<(Ex, u32)>()), admit)?;
                    visited.reserve(grown - visited.len());
                }
                visited.insert(seed_ex, id);
                if stack.capacity() == 0 {
                    take_scratch(4 * size_of::<Ex>(), admit)?;
                    stack.reserve_exact(4);
                }
                stack.push(seed_ex);
                while let Some(u) = stack.pop() {
                    tick(1)?;
                    if !above.contains_key(&u) && above.len() == above.capacity() {
                        let grown = above.capacity().saturating_mul(2).max(4);
                        take_scratch(hash_table_bytes(grown, size_of::<(Ex, Vec<u32>)>()), admit)?;
                        above.reserve(grown - above.len());
                    }
                    let entry = above.entry(u).or_default();
                    if entry.len() == entry.capacity() {
                        let grown = entry.capacity().saturating_mul(2).max(4);
                        take_scratch(grown.saturating_mul(size_of::<u32>()), admit)?;
                        entry.reserve_exact(grown - entry.len());
                    }
                    entry.push(id);
                    let Some(preds) = rev_adj.get(&u) else {
                        continue;
                    };
                    for (at, &p) in preds.iter().enumerate() {
                        if at > 0 && at.is_multiple_of(32) {
                            tick(1)?;
                        }
                        if p == top_ex || p == bottom_ex || visited.get(&p) == Some(&id) {
                            continue;
                        }
                        if visited.len() == visited.capacity() {
                            let grown = visited.capacity().saturating_mul(2).max(4);
                            take_scratch(hash_table_bytes(grown, size_of::<(Ex, u32)>()), admit)?;
                            visited.reserve(grown - visited.len());
                        }
                        visited.insert(p, id);
                        if stack.len() == stack.capacity() {
                            let grown = stack.capacity().saturating_mul(2).max(4);
                            take_scratch(grown.saturating_mul(size_of::<Ex>()), admit)?;
                            stack.reserve_exact(grown - stack.len());
                        }
                        stack.push(p);
                    }
                }
            }
            drop(visited);
            drop(stack);
            drop(members);
            DisjTags {
                above,
                partners,
                narrow_sets,
                wide,
            }
        };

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
            .saturating_add(
                self.subset_exists
                    .capacity()
                    .saturating_mul(size_of::<SignedOverlap>()),
            )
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
        for (_, pos, neg, _) in &self.subset_exists {
            tick(1)?;
            total = total
                .saturating_add(pos.capacity().saturating_mul(size_of::<u32>()))
                .saturating_add(neg.capacity().saturating_mul(size_of::<u32>()));
        }
        for expr in self.exist_filler.values() {
            tick(1)?;
            total = total.saturating_add(expr.bytes());
        }
        for v in self.disjoint_with_atom.values() {
            tick(1)?;
            total = total.saturating_add(v.capacity().saturating_mul(size_of::<u32>()));
        }
        total = total.saturating_add(self.filler_disj_tags.bytes_poll(tick)?);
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
                .map(|(_, pos, neg, _)| {
                    size_of::<SignedOverlap>() + (pos.len() + neg.len()) * size_of::<u32>()
                })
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
            + self.filler_disj_tags.logical_bytes()
            + self.tracked_roles.len() * size_of::<Role>()
            + self.bg.logical_bytes()
    }

    /// Whether `self` and `other` have the exact same compact-minimum holders and bounds
    /// (`kind == Min && n > max_min`), polling on every visited premise and filler node
    /// with zero scratch allocations.
    pub(crate) fn same_compact_mins_poll<E>(
        &self,
        other: &Self,
        max_min: u64,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<bool, E> {
        if self.compact_min_holders.len() != other.compact_min_holders.len() {
            return Ok(false);
        }
        for &h in &self.compact_min_holders {
            tick(1)?;
            if !other.compact_min_holders.contains(&h) {
                return Ok(false);
            }
            let Some(a_ids) = self.by_holder.get(&h) else {
                return Ok(false);
            };
            let Some(b_ids) = other.by_holder.get(&h) else {
                return Ok(false);
            };
            let mut a_count = 0usize;
            for &aid in a_ids {
                tick(1)?;
                let ap = &self.premises[aid as usize];
                if ap.kind == CardKind::Min && ap.n > max_min {
                    a_count += 1;
                    let mut matched = false;
                    for &bid in b_ids {
                        tick(1)?;
                        let bp = &other.premises[bid as usize];
                        if bp.kind == CardKind::Min
                            && bp.n == ap.n
                            && bp.role == ap.role
                            && filler_eq_poll(&bp.filler, &ap.filler, tick)?
                        {
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        return Ok(false);
                    }
                }
            }
            let mut b_count = 0usize;
            for &bid in b_ids {
                tick(1)?;
                let bp = &other.premises[bid as usize];
                if bp.kind == CardKind::Min && bp.n > max_min {
                    b_count += 1;
                    if a_count > 1 {
                        let mut matched = false;
                        for &aid in a_ids {
                            tick(1)?;
                            let ap = &self.premises[aid as usize];
                            if ap.kind == CardKind::Min
                                && ap.n == bp.n
                                && ap.role == bp.role
                                && filler_eq_poll(&ap.filler, &bp.filler, tick)?
                            {
                                matched = true;
                                break;
                            }
                        }
                        if !matched {
                            return Ok(false);
                        }
                    }
                }
            }
            if a_count != b_count {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Cooperatively compares every semantic table in `self` and `other` without allocating,
    /// polling inside vector payloads in bounded spans and walking nested fillers by node.
    pub(crate) fn equals_poll<E>(
        &self,
        other: &Self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<bool, E> {
        if self.premises.len() != other.premises.len()
            || self.targets.len() != other.targets.len()
            || self.universals.len() != other.universals.len()
            || self.subset_exists.len() != other.subset_exists.len()
            || self.ex_to_atom.len() != other.ex_to_atom.len()
            || self.exist_filler.len() != other.exist_filler.len()
            || self.disjoint_with_atom.len() != other.disjoint_with_atom.len()
            || self.filler_disj_tags.len() != other.filler_disj_tags.len()
            || self.tracked_roles.len() != other.tracked_roles.len()
            || self.bg.role_supers.len() != other.bg.role_supers.len()
            || self.bg.role_disjoint.len() != other.bg.role_disjoint.len()
            || self.bg.role_ranges.len() != other.bg.role_ranges.len()
            || self.bg.atom_subs.len() != other.bg.atom_subs.len()
            || self.bg.atom_disjoint.len() != other.bg.atom_disjoint.len()
            || self.bg.atom_clauses.len() != other.bg.atom_clauses.len()
            || self.bg.atom_caps.len() != other.bg.atom_caps.len()
            || self.bg.projection_incomplete != other.bg.projection_incomplete
        {
            return Ok(false);
        }
        for (a, b) in self.premises.iter().zip(&other.premises) {
            tick(1)?;
            if a.holder != b.holder
                || a.role != b.role
                || a.kind != b.kind
                || a.n != b.n
                || !filler_eq_poll(&a.filler, &b.filler, tick)?
            {
                return Ok(false);
            }
        }
        for (a, b) in self.targets.iter().zip(&other.targets) {
            tick(1)?;
            if a.guard != b.guard
                || !card_query_eq_poll(&a.query, &b.query, tick)?
                || !slice_eq_poll(&a.head, &b.head, tick)?
            {
                return Ok(false);
            }
        }
        for (k, (ar, af)) in &self.universals {
            tick(1)?;
            let Some((br, bf)) = other.universals.get(k) else {
                return Ok(false);
            };
            if ar != br || !filler_eq_poll(af, bf, tick)? {
                return Ok(false);
            }
        }
        for ((ar, apos, aneg, aex), (br, bpos, bneg, bex)) in
            self.subset_exists.iter().zip(&other.subset_exists)
        {
            tick(1)?;
            if ar != br
                || aex != bex
                || !slice_eq_poll(apos, bpos, tick)?
                || !slice_eq_poll(aneg, bneg, tick)?
            {
                return Ok(false);
            }
        }
        for (k, v) in &self.ex_to_atom {
            tick(1)?;
            if other.ex_to_atom.get(k) != Some(v) {
                return Ok(false);
            }
        }
        for (k, af) in &self.exist_filler {
            tick(1)?;
            let Some(bf) = other.exist_filler.get(k) else {
                return Ok(false);
            };
            if !filler_eq_poll(af, bf, tick)? {
                return Ok(false);
            }
        }
        for (k, av) in &self.disjoint_with_atom {
            tick(1)?;
            let Some(bv) = other.disjoint_with_atom.get(k) else {
                return Ok(false);
            };
            if !slice_eq_poll(av, bv, tick)? {
                return Ok(false);
            }
        }
        if !self
            .filler_disj_tags
            .equals_poll(&other.filler_disj_tags, tick)?
        {
            return Ok(false);
        }
        for r in &self.tracked_roles {
            tick(1)?;
            if !other.tracked_roles.contains(r) {
                return Ok(false);
            }
        }
        for (k, av) in &self.bg.role_supers {
            tick(1)?;
            let Some(bv) = other.bg.role_supers.get(k) else {
                return Ok(false);
            };
            if !slice_eq_poll(av, bv, tick)? {
                return Ok(false);
            }
        }
        for (ga, gb) in self.bg.role_disjoint.iter().zip(&other.bg.role_disjoint) {
            tick(1)?;
            if !slice_eq_poll(ga, gb, tick)? {
                return Ok(false);
            }
        }
        for ((ar, af), (br, bf)) in self.bg.role_ranges.iter().zip(&other.bg.role_ranges) {
            tick(1)?;
            if ar != br || !filler_eq_poll(af, bf, tick)? {
                return Ok(false);
            }
        }
        if !slice_eq_poll(&self.bg.atom_subs, &other.bg.atom_subs, tick)? {
            return Ok(false);
        }
        for (av, bv) in self.bg.atom_disjoint.iter().zip(&other.bg.atom_disjoint) {
            tick(1)?;
            if !slice_eq_poll(av, bv, tick)? {
                return Ok(false);
            }
        }
        for ((ab, ah), (bb, bh)) in self.bg.atom_clauses.iter().zip(&other.bg.atom_clauses) {
            tick(1)?;
            if !slice_eq_poll(ab, bb, tick)? || !slice_eq_poll(ah, bh, tick)? {
                return Ok(false);
            }
        }
        if !slice_eq_poll(&self.bg.atom_caps, &other.bg.atom_caps, tick)? {
            return Ok(false);
        }
        Ok(true)
    }

    /// Marks every expression `e < changed.len()` that can trigger `algebraic_card` or
    /// conditional-holder resolution in an unrooted kept context.
    pub(crate) fn mark_triggers_poll<E>(
        &self,
        old_heads: Option<&[super::index::Head]>,
        changed: &mut [bool],
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E> {
        for &e in self.by_holder.keys() {
            tick(1)?;
            if let Some(c) = changed.get_mut(e as usize) {
                *c = true;
            }
        }
        for &e in &self.target_guards {
            tick(1)?;
            if let Some(c) = changed.get_mut(e as usize) {
                *c = true;
            }
        }
        for &e in self.universals.keys() {
            tick(1)?;
            if let Some(c) = changed.get_mut(e as usize) {
                *c = true;
            }
        }
        if let Some(heads) = old_heads {
            for (e, h) in heads.iter().enumerate().take(changed.len()) {
                tick(1)?;
                let hit = match h.node {
                    super::index::Node::Forall(r, _) | super::index::Node::Exist(r, _) => {
                        self.tracked_roles.contains(&r)
                    }
                    super::index::Node::SelfLoop(_) => true,
                    _ => false,
                };
                if hit {
                    changed[e] = true;
                }
            }
        }
        Ok(())
    }
}

// ============================================================================
// Tableau-Facing Counted-Proxy Region Enumeration & Local ILP API
// ============================================================================

/// Compact multiword bitset with arbitrary bit width (no 63-bit cap).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct WordSet {
    words: Box<[u64]>,
}

impl WordSet {
    #[inline]
    pub(crate) fn word_count(nbits: usize) -> usize {
        nbits.div_ceil(64)
    }

    pub(crate) fn new(nbits: usize) -> Self {
        Self {
            words: vec![0u64; Self::word_count(nbits)].into_boxed_slice(),
        }
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.words.len().saturating_mul(size_of::<u64>())
    }

    #[inline]
    pub(crate) fn set(&mut self, i: usize) {
        let w = i / 64;
        if w < self.words.len() {
            self.words[w] |= 1u64 << (i % 64);
        }
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> bool {
        let w = i / 64;
        w < self.words.len() && ((self.words[w] >> (i % 64)) & 1 != 0)
    }

    pub(crate) fn iter_ones(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().enumerate().flat_map(|(wi, &word)| {
            let base = wi * 64;
            WordOnes { word, base }
        })
    }
}

struct WordOnes {
    word: u64,
    base: usize,
}

impl Iterator for WordOnes {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.word == 0 {
            return None;
        }
        let tz = self.word.trailing_zeros() as usize;
        self.word &= self.word - 1;
        Some(self.base + tz)
    }
}

/// One cardinality row on a source node in a connected forward role component:
/// `min <= |{ y : r(x, y) and y |= filler }| <= max`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CountRow {
    /// Local role index in [`CountInterface::roles`].
    pub(crate) role: usize,
    /// Optional `(local_pred_idx, positive)` filler; `None` represents `owl:Thing`.
    pub(crate) filler: Option<(usize, bool)>,
    /// Inclusive lower bound (`0` if unconstrained below).
    pub(crate) min: u128,
    /// Optional inclusive upper bound (`None` if unconstrained above).
    pub(crate) max: Option<u128>,
}

/// A universal or range clause triggered on a successor when `role` is present on the edge.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CountRoleClause {
    /// Local role index in [`CountInterface::roles`].
    pub(crate) role: usize,
    /// Disjunction of `(local_pred_idx, positive)` literals; empty forbids `role`.
    pub(crate) literals: Vec<(usize, bool)>,
}

impl CountRoleClause {
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.literals
            .capacity()
            .saturating_mul(size_of::<(usize, bool)>())
    }
}

/// A distinct named anchor's resolved role mask and predicate valuation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AnchorChoice {
    /// Representative tableau node ID of this distinct anchor.
    pub(crate) rep: u32,
    /// Upward-closed local role indices present on `(source -> rep)`.
    pub(crate) roles: WordSet,
    /// Local predicates satisfied on `rep`.
    pub(crate) positive: WordSet,
    /// Local predicates falsified on `rep`.
    pub(crate) negative: WordSet,
}

impl AnchorChoice {
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.roles
            .heap_bytes()
            .saturating_add(self.positive.heap_bytes())
            .saturating_add(self.negative.heap_bytes())
    }
}

/// One observer guard in a [`CountInterface`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CountObserver {
    pub(crate) role: usize,
    pub(crate) target: Option<(usize, bool)>,
    pub(crate) effect: u32,
}

/// Local counted-successor interface for one source node and connected role component.
#[derive(Clone, Debug)]
pub(crate) struct CountInterface {
    /// Sorted unique forward KB role IDs in this component.
    pub(crate) roles: Vec<u32>,
    /// Upward closure within local role indices: `role_sup[i]` includes `i`.
    pub(crate) role_sup: Vec<Vec<usize>>,
    /// Symmetric pairwise disjoint local role indices.
    pub(crate) role_disjoint: Vec<Vec<usize>>,
    /// Interned semantic KB concept IDs for local predicates `0..preds.len()`.
    pub(crate) preds: Vec<u32>,
    /// Active cardinality rows (min/max/exact/existential).
    pub(crate) rows: Vec<CountRow>,
    /// Active observer guards.
    pub(crate) observers: Vec<CountObserver>,
    /// Universal and range clauses active on this source node.
    pub(crate) role_clauses: Vec<CountRoleClause>,
    /// Local predicates forced false on every anonymous column (e.g. positive nominals).
    pub(crate) forced_false_anon: Vec<usize>,
    /// Local predicates forced true on every anonymous column.
    pub(crate) forced_true_anon: Vec<usize>,
    /// Distinct named anchors with resolved roles and predicate valuations.
    pub(crate) anchors: Vec<AnchorChoice>,
}

impl CountInterface {
    pub(crate) fn heap_bytes(&self) -> usize {
        let role_sup_inner: usize = self
            .role_sup
            .iter()
            .map(|v| v.capacity().saturating_mul(size_of::<usize>()))
            .sum();
        let role_disj_inner: usize = self
            .role_disjoint
            .iter()
            .map(|v| v.capacity().saturating_mul(size_of::<usize>()))
            .sum();
        let rc_inner: usize = self
            .role_clauses
            .iter()
            .map(CountRoleClause::heap_bytes)
            .sum();
        let anc_inner: usize = self.anchors.iter().map(AnchorChoice::heap_bytes).sum();
        self.roles
            .capacity()
            .saturating_mul(size_of::<u32>())
            .saturating_add(
                self.role_sup
                    .capacity()
                    .saturating_mul(size_of::<Vec<usize>>()),
            )
            .saturating_add(role_sup_inner)
            .saturating_add(
                self.role_disjoint
                    .capacity()
                    .saturating_mul(size_of::<Vec<usize>>()),
            )
            .saturating_add(role_disj_inner)
            .saturating_add(self.preds.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.rows.capacity().saturating_mul(size_of::<CountRow>()))
            .saturating_add(
                self.observers
                    .capacity()
                    .saturating_mul(size_of::<CountObserver>()),
            )
            .saturating_add(
                self.role_clauses
                    .capacity()
                    .saturating_mul(size_of::<CountRoleClause>()),
            )
            .saturating_add(rc_inner)
            .saturating_add(
                self.forced_false_anon
                    .capacity()
                    .saturating_mul(size_of::<usize>()),
            )
            .saturating_add(
                self.forced_true_anon
                    .capacity()
                    .saturating_mul(size_of::<usize>()),
            )
            .saturating_add(
                self.anchors
                    .capacity()
                    .saturating_mul(size_of::<AnchorChoice>()),
            )
            .saturating_add(anc_inner)
    }
}

/// Told subsumption and disjointness facts projected onto local predicate indices `0..npreds`.
#[derive(Clone, Debug, Default)]
pub(crate) struct CountTold {
    /// `implies[i]`: local predicates `j` implied by `+i` (`+i -> +j`).
    pub(crate) implies: Vec<Vec<usize>>,
    /// `implied_by[j]`: local predicates `i` implying `j` (`-j -> -i`).
    pub(crate) implied_by: Vec<Vec<usize>>,
    /// `disjoint[i]`: local predicates `j` pairwise disjoint from `i` (`+i -> -j`).
    pub(crate) disjoint: Vec<Vec<usize>>,
    /// Wide n-ary disjoint group hits per predicate: `(local_group_id, member_atom_id)`.
    pub(crate) pred_disj_groups: Vec<Vec<(usize, u32)>>,
    /// Members of each local wide disjoint group: `(local_pred_idx, member_atom_id)`.
    pub(crate) disj_group_members: Vec<Vec<(usize, u32)>>,
    /// `unsat[i]`: true if predicate `i` is told-unsatisfiable (`-i` forced).
    pub(crate) unsat: Vec<bool>,
    /// Additional propositional clauses over `(local_pred_idx, positive)` (e.g. `And`/`Or` links).
    pub(crate) clauses: Vec<Vec<(usize, bool)>>,
}

/// An upward-closed, disjointness-consistent anonymous region signature.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct RegionKey {
    pub(crate) roles: WordSet,
    pub(crate) positive: WordSet,
    pub(crate) negative: WordSet,
}

impl RegionKey {
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.roles
            .heap_bytes()
            .saturating_add(self.positive.heap_bytes())
            .saturating_add(self.negative.heap_bytes())
    }

    #[inline]
    pub(crate) fn matches_row(&self, row: &CountRow) -> bool {
        if !self.roles.get(row.role) {
            return false;
        }
        match row.filler {
            None => true,
            Some((p, true)) => self.positive.get(p),
            Some((p, false)) => self.negative.get(p),
        }
    }
}

impl AnchorChoice {
    #[inline]
    pub(crate) fn matches_row(&self, row: &CountRow) -> bool {
        if !self.roles.get(row.role) {
            return false;
        }
        match row.filler {
            None => true,
            Some((p, true)) => self.positive.get(p),
            Some((p, false)) => self.negative.get(p),
        }
    }
}

/// Budgets for counted-proxy region enumeration and local ILP solving.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CountBudget {
    pub(crate) max_role_masks: usize,
    pub(crate) max_regions: usize,
    pub(crate) ilp: SolveBudget,
}

impl Default for CountBudget {
    fn default() -> Self {
        Self {
            max_role_masks: 256,
            max_regions: 2048,
            ilp: SolveBudget {
                max_pivots: 8192,
                max_bb_nodes: 512,
                max_regions: 2048,
                max_roles: 32,
                max_atoms: 128,
            },
        }
    }
}

/// Outcome of [`enumerate_regions_pruned`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegionEnumStatus {
    Complete,
    Budget,
    Stopped,
}

/// Assumption on one anonymous region column in [`solve_count_plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColumnAssumption {
    Zero,
    Positive,
}

/// A local counted-successor ILP problem over enumerated anonymous columns and distinct anchors.
#[derive(Clone, Debug)]
pub(crate) struct CountProblem {
    pub(crate) columns: Vec<RegionKey>,
    pub(crate) rows: Vec<CountRow>,
    pub(crate) anchor_choices: Vec<AnchorChoice>,
}

/// Exact integer multiplicity plan for the anonymous columns of a [`CountProblem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CountPlan {
    pub(crate) counts: Vec<u128>,
}

/// Outcome of [`solve_count_plan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CountSolveStatus {
    Witness(CountPlan),
    ProvedInfeasible,
    Budget,
    Stopped,
}

fn enumerate_regions_tracked<F>(
    interface: &CountInterface,
    told: &CountTold,
    budget: CountBudget,
    hooks: &mut HookTracker<'_>,
    mut emit: F,
) -> RegionEnumStatus
where
    F: FnMut(RegionKey, &mut HookTracker<'_>) -> Result<(), RegionEnumStatus>,
{
    if hooks.poll(1) {
        return RegionEnumStatus::Stopped;
    }
    let nroles = interface.roles.len();
    let npreds = interface.preds.len();
    if nroles == 0 {
        return RegionEnumStatus::Complete;
    }
    if nroles > budget.ilp.max_roles || npreds > budget.ilp.max_atoms {
        return RegionEnumStatus::Budget;
    }

    // Build reverse role-subsumption adjacency (`role_sub[u]` = roles `r` with `r ⊑ u`).
    let sub_outer = nroles.saturating_mul(size_of::<Vec<usize>>());
    let role_ws_bytes = sub_outer
        .saturating_add(nroles.saturating_mul(size_of::<i8>() + 2 * size_of::<usize>()))
        .saturating_add(nroles.saturating_mul(size_of::<(usize, usize, u8)>()));
    if !hooks.take(role_ws_bytes) {
        return RegionEnumStatus::Stopped;
    }

    let mut role_sub: Vec<Vec<usize>> = vec![Vec::new(); nroles];
    let mut setup_steps = 0usize;
    for (r, sups) in interface.role_sup.iter().enumerate() {
        for &u in sups {
            setup_steps += 1;
            if setup_steps.is_multiple_of(32) && hooks.poll(1) {
                return RegionEnumStatus::Stopped;
            }
            if u < nroles && u != r {
                let Some(old_bytes) = admit_vec_push(&role_sub[u], hooks) else {
                    return RegionEnumStatus::Stopped;
                };
                role_sub[u].push(r);
                hooks.release(old_bytes);
            }
        }
    }

    // Build predicate clause occurrence index (`told.clauses` followed by `interface.role_clauses`).
    let n_told_clauses = told.clauses.len();
    let total_clauses = n_told_clauses.saturating_add(interface.role_clauses.len());
    let pred_ws_bytes = npreds
        .saturating_mul(
            size_of::<i8>()
                + 2 * size_of::<usize>()
                + size_of::<Vec<usize>>()
                + size_of::<(usize, usize, u8)>(),
        )
        .saturating_add(total_clauses.saturating_mul(size_of::<bool>()));
    if !hooks.take(pred_ws_bytes) {
        return RegionEnumStatus::Stopped;
    }

    let mut pred_clauses: Vec<Vec<usize>> = vec![Vec::new(); npreds];
    let clauses = told
        .clauses
        .iter()
        .map(Vec::as_slice)
        .chain(interface.role_clauses.iter().map(|c| c.literals.as_slice()));
    for (ci, clause) in clauses.enumerate() {
        for &(p, _) in clause {
            setup_steps += 1;
            if setup_steps.is_multiple_of(32) && hooks.poll(1) {
                return RegionEnumStatus::Stopped;
            }
            if let Some(posts) = pred_clauses.get_mut(p) {
                let Some(old_bytes) = admit_vec_push(posts, hooks) else {
                    return RegionEnumStatus::Stopped;
                };
                posts.push(ci);
                hooks.release(old_bytes);
            }
        }
    }
    for list in &mut pred_clauses {
        setup_steps += 1;
        if setup_steps.is_multiple_of(32) && hooks.poll(1) {
            return RegionEnumStatus::Stopped;
        }
        list.sort_unstable();
        list.dedup();
    }

    let clause_lits = |ci: usize| -> &[(usize, bool)] {
        if ci < n_told_clauses {
            &told.clauses[ci]
        } else {
            &interface.role_clauses[ci - n_told_clauses].literals
        }
    };

    // Reusable buffers for role DFS and predicate DFS.
    let mut rval: Vec<i8> = vec![0; nroles];
    let mut rtrail: Vec<usize> = Vec::with_capacity(nroles);
    let mut rqueue: Vec<usize> = Vec::with_capacity(nroles);
    let mut rstack: Vec<(usize, usize, u8)> = Vec::with_capacity(nroles);

    let mut pval: Vec<i8> = vec![0; npreds];
    let mut ptrail: Vec<usize> = Vec::with_capacity(npreds);
    let mut pqueue: Vec<usize> = Vec::with_capacity(npreds);
    let mut pstack: Vec<(usize, usize, u8)> = Vec::with_capacity(npreds);
    let mut clause_active: Vec<bool> = vec![false; total_clauses];

    let assign_role = |r: usize,
                       val: i8,
                       rval: &mut [i8],
                       rtrail: &mut Vec<usize>,
                       rqueue: &mut Vec<usize>|
     -> bool {
        if rval[r] == val {
            return true;
        }
        if rval[r] == -val {
            return false;
        }
        rval[r] = val;
        rtrail.push(r);
        rqueue.push(r);
        true
    };

    let propagate_roles = |rval: &mut [i8],
                           rtrail: &mut Vec<usize>,
                           rqueue: &mut Vec<usize>,
                           hooks: &mut HookTracker<'_>|
     -> Result<bool, RegionEnumStatus> {
        let mut head = 0usize;
        while head < rqueue.len() {
            if head.is_multiple_of(32) && hooks.poll(1) {
                rqueue.clear();
                return Err(RegionEnumStatus::Stopped);
            }
            let r = rqueue[head];
            head += 1;
            if rval[r] == 1 {
                for &u in &interface.role_sup[r] {
                    if u < nroles && !assign_role(u, 1, rval, rtrail, rqueue) {
                        rqueue.clear();
                        return Ok(false);
                    }
                }
                for &d in &interface.role_disjoint[r] {
                    if d < nroles && !assign_role(d, -1, rval, rtrail, rqueue) {
                        rqueue.clear();
                        return Ok(false);
                    }
                }
            } else if rval[r] == -1 {
                for &sub in &role_sub[r] {
                    if !assign_role(sub, -1, rval, rtrail, rqueue) {
                        rqueue.clear();
                        return Ok(false);
                    }
                }
            }
        }
        rqueue.clear();
        Ok(true)
    };

    // Empty role clauses (`∀r.⊥`) forbid role `r` upfront.
    for rc in &interface.role_clauses {
        if rc.literals.is_empty()
            && rc.role < nroles
            && !assign_role(rc.role, -1, &mut rval, &mut rtrail, &mut rqueue)
        {
            return RegionEnumStatus::Complete;
        }
    }
    match propagate_roles(&mut rval, &mut rtrail, &mut rqueue, hooks) {
        Ok(true) => {}
        Ok(false) => return RegionEnumStatus::Complete,
        Err(st) => return st,
    }

    let assign_pred = |p: usize,
                       val: i8,
                       pval: &mut [i8],
                       ptrail: &mut Vec<usize>,
                       pqueue: &mut Vec<usize>|
     -> bool {
        if pval[p] == val {
            return true;
        }
        if pval[p] == -val {
            return false;
        }
        pval[p] = val;
        ptrail.push(p);
        pqueue.push(p);
        true
    };

    let mut role_masks_emitted = 0usize;
    let mut regions_emitted = 0usize;
    let role_words_bytes = WordSet::word_count(nroles).saturating_mul(size_of::<u64>());
    let pred_words_bytes = WordSet::word_count(npreds).saturating_mul(size_of::<u64>());
    let region_heap_bytes = role_words_bytes.saturating_add(pred_words_bytes.saturating_mul(2));

    // Helper: run predicate DFS for a complete non-empty role mask.
    let mut run_pred_dfs = |roles_bits: &WordSet,
                            pval: &mut [i8],
                            ptrail: &mut Vec<usize>,
                            pqueue: &mut Vec<usize>,
                            pstack: &mut Vec<(usize, usize, u8)>,
                            clause_active: &mut [bool],
                            hooks: &mut HookTracker<'_>|
     -> Result<(), RegionEnumStatus> {
        if hooks.poll(1) {
            return Err(RegionEnumStatus::Stopped);
        }
        if npreds == 0 {
            if regions_emitted >= budget.max_regions {
                return Err(RegionEnumStatus::Budget);
            }
            if !hooks.take(region_heap_bytes) {
                return Err(RegionEnumStatus::Stopped);
            }
            regions_emitted += 1;
            let rk = RegionKey {
                roles: roles_bits.clone(),
                positive: WordSet::new(0),
                negative: WordSet::new(0),
            };
            emit(rk, hooks)?;
            return Ok(());
        }

        pval.fill(0);
        ptrail.clear();
        pqueue.clear();
        pstack.clear();

        // Mark clauses active for this role mask.
        let mut act_steps = 0usize;
        for slot in &mut clause_active[..n_told_clauses] {
            act_steps += 1;
            if act_steps.is_multiple_of(32) && hooks.poll(1) {
                return Err(RegionEnumStatus::Stopped);
            }
            *slot = true;
        }
        for (ri, rc) in interface.role_clauses.iter().enumerate() {
            act_steps += 1;
            if act_steps.is_multiple_of(32) && hooks.poll(1) {
                return Err(RegionEnumStatus::Stopped);
            }
            clause_active[n_told_clauses + ri] = roles_bits.get(rc.role);
        }

        let propagate_preds = |pval: &mut [i8],
                               ptrail: &mut Vec<usize>,
                               pqueue: &mut Vec<usize>,
                               clause_active: &[bool],
                               hooks: &mut HookTracker<'_>|
         -> Result<bool, RegionEnumStatus> {
            let mut head = 0usize;
            let mut scan_steps = 0usize;
            while head < pqueue.len() {
                if head.is_multiple_of(16) && hooks.poll(1) {
                    pqueue.clear();
                    return Err(RegionEnumStatus::Stopped);
                }
                let p = pqueue[head];
                head += 1;
                if pval[p] == 1 {
                    if let Some(imps) = told.implies.get(p) {
                        for &q in imps {
                            scan_steps += 1;
                            if scan_steps.is_multiple_of(32) && hooks.poll(1) {
                                pqueue.clear();
                                return Err(RegionEnumStatus::Stopped);
                            }
                            if q < npreds && !assign_pred(q, 1, pval, ptrail, pqueue) {
                                pqueue.clear();
                                return Ok(false);
                            }
                        }
                    }
                    if let Some(disjs) = told.disjoint.get(p) {
                        for &d in disjs {
                            scan_steps += 1;
                            if scan_steps.is_multiple_of(32) && hooks.poll(1) {
                                pqueue.clear();
                                return Err(RegionEnumStatus::Stopped);
                            }
                            if d < npreds && !assign_pred(d, -1, pval, ptrail, pqueue) {
                                pqueue.clear();
                                return Ok(false);
                            }
                        }
                    }
                    if let Some(groups) = told.pred_disj_groups.get(p) {
                        for &(g, mem_p) in groups {
                            if let Some(members) = told.disj_group_members.get(g) {
                                for &(other_p, mem_o) in members {
                                    scan_steps += 1;
                                    if scan_steps.is_multiple_of(32) && hooks.poll(1) {
                                        pqueue.clear();
                                        return Err(RegionEnumStatus::Stopped);
                                    }
                                    if mem_o != mem_p
                                        && other_p < npreds
                                        && !assign_pred(other_p, -1, pval, ptrail, pqueue)
                                    {
                                        pqueue.clear();
                                        return Ok(false);
                                    }
                                }
                            }
                        }
                    }
                } else if pval[p] == -1
                    && let Some(subs) = told.implied_by.get(p)
                {
                    for &s in subs {
                        scan_steps += 1;
                        if scan_steps.is_multiple_of(32) && hooks.poll(1) {
                            pqueue.clear();
                            return Err(RegionEnumStatus::Stopped);
                        }
                        if s < npreds && !assign_pred(s, -1, pval, ptrail, pqueue) {
                            pqueue.clear();
                            return Ok(false);
                        }
                    }
                }
                for &ci in &pred_clauses[p] {
                    scan_steps += 1;
                    if scan_steps.is_multiple_of(32) && hooks.poll(1) {
                        pqueue.clear();
                        return Err(RegionEnumStatus::Stopped);
                    }
                    if !clause_active[ci] {
                        continue;
                    }
                    let lits = clause_lits(ci);
                    let mut sat = false;
                    let mut unassigned_count = 0usize;
                    let mut last_unassigned: (usize, bool) = (0, false);
                    for &(lp, want_pos) in lits {
                        scan_steps += 1;
                        if scan_steps.is_multiple_of(32) && hooks.poll(1) {
                            pqueue.clear();
                            return Err(RegionEnumStatus::Stopped);
                        }
                        let v = pval[lp];
                        if (want_pos && v == 1) || (!want_pos && v == -1) {
                            sat = true;
                            break;
                        }
                        if v == 0 {
                            unassigned_count += 1;
                            last_unassigned = (lp, want_pos);
                            if unassigned_count > 1 {
                                break;
                            }
                        }
                    }
                    if sat {
                        continue;
                    }
                    if unassigned_count == 0 {
                        pqueue.clear();
                        return Ok(false);
                    }
                    if unassigned_count == 1 {
                        let (up, want_pos) = last_unassigned;
                        let target_v = if want_pos { 1 } else { -1 };
                        if !assign_pred(up, target_v, pval, ptrail, pqueue) {
                            pqueue.clear();
                            return Ok(false);
                        }
                    }
                }
            }
            pqueue.clear();
            Ok(true)
        };

        // Initial forced predicate assignments.
        let mut init_steps = 0usize;
        for (p, &is_unsat) in told.unsat.iter().enumerate().take(npreds) {
            init_steps += 1;
            if init_steps.is_multiple_of(32) && hooks.poll(1) {
                return Err(RegionEnumStatus::Stopped);
            }
            if is_unsat && !assign_pred(p, -1, pval, ptrail, pqueue) {
                return Ok(());
            }
        }
        for &p in &interface.forced_false_anon {
            init_steps += 1;
            if init_steps.is_multiple_of(32) && hooks.poll(1) {
                return Err(RegionEnumStatus::Stopped);
            }
            if p < npreds && !assign_pred(p, -1, pval, ptrail, pqueue) {
                return Ok(());
            }
        }
        for &p in &interface.forced_true_anon {
            init_steps += 1;
            if init_steps.is_multiple_of(32) && hooks.poll(1) {
                return Err(RegionEnumStatus::Stopped);
            }
            if p < npreds && !assign_pred(p, 1, pval, ptrail, pqueue) {
                return Ok(());
            }
        }
        for (ci, &is_active) in clause_active.iter().enumerate().take(total_clauses) {
            init_steps += 1;
            if init_steps.is_multiple_of(32) && hooks.poll(1) {
                return Err(RegionEnumStatus::Stopped);
            }
            if !is_active {
                continue;
            }
            let lits = clause_lits(ci);
            if lits.is_empty() {
                return Ok(());
            }
            if lits.len() == 1 {
                let (lp, want_pos) = lits[0];
                if lp < npreds
                    && !assign_pred(lp, if want_pos { 1 } else { -1 }, pval, ptrail, pqueue)
                {
                    return Ok(());
                }
            }
        }
        if !propagate_preds(pval, ptrail, pqueue, clause_active, hooks)? {
            return Ok(());
        }

        // Iterative DFS over unassigned predicates: branch +1 then -1.
        let mut search_from = 0usize;
        loop {
            if hooks.poll(1) {
                return Err(RegionEnumStatus::Stopped);
            }
            let next_unassigned = (search_from..npreds).find(|&i| pval[i] == 0);
            if let Some(p) = next_unassigned {
                let mark = ptrail.len();
                pstack.push((p, mark, 0));
                if assign_pred(p, 1, pval, ptrail, pqueue)
                    && propagate_preds(pval, ptrail, pqueue, clause_active, hooks)?
                {
                    search_from = p + 1;
                    continue;
                }
                // Branch +1 conflicted immediately; backtrack loop will try -1.
            } else {
                // Leaf: all predicates assigned.
                if regions_emitted >= budget.max_regions {
                    return Err(RegionEnumStatus::Budget);
                }
                if !hooks.take(region_heap_bytes) {
                    return Err(RegionEnumStatus::Stopped);
                }
                regions_emitted += 1;
                let mut pos = WordSet::new(npreds);
                let mut neg = WordSet::new(npreds);
                for (i, &v) in pval.iter().enumerate() {
                    if v == 1 {
                        pos.set(i);
                    } else {
                        neg.set(i);
                    }
                }
                let rk = RegionKey {
                    roles: roles_bits.clone(),
                    positive: pos,
                    negative: neg,
                };
                emit(rk, hooks)?;
            }

            // Backtrack to the most recent predicate frame that still has its `-1` branch.
            let mut resumed = false;
            while let Some((p, mark, phase)) = pstack.pop() {
                while ptrail.len() > mark {
                    let u = ptrail.pop().unwrap();
                    pval[u] = 0;
                }
                if phase == 0 {
                    pstack.push((p, mark, 1));
                    if assign_pred(p, -1, pval, ptrail, pqueue)
                        && propagate_preds(pval, ptrail, pqueue, clause_active, hooks)?
                    {
                        search_from = p + 1;
                        resumed = true;
                        break;
                    }
                }
            }
            if !resumed {
                return Ok(());
            }
        }
    };

    // Iterative role mask DFS: branch +1 then -1.
    let mut role_from = 0usize;
    'roles: loop {
        if hooks.poll(1) {
            break RegionEnumStatus::Stopped;
        }
        let next_role = (role_from..nroles).find(|&i| rval[i] == 0);
        if let Some(r) = next_role {
            let mark = rtrail.len();
            rstack.push((r, mark, 0));
            if assign_role(r, 1, &mut rval, &mut rtrail, &mut rqueue) {
                match propagate_roles(&mut rval, &mut rtrail, &mut rqueue, hooks) {
                    Ok(true) => {
                        role_from = r + 1;
                        continue;
                    }
                    Ok(false) => {}
                    Err(st) => break st,
                }
            }
        } else {
            // Complete role mask assignment; emit only non-empty masks.
            if rval.contains(&1) {
                if role_masks_emitted >= budget.max_role_masks {
                    break RegionEnumStatus::Budget;
                }
                role_masks_emitted += 1;
                if !hooks.take(role_words_bytes) {
                    break RegionEnumStatus::Stopped;
                }
                let mut roles_bits = WordSet::new(nroles);
                for (i, &v) in rval.iter().enumerate() {
                    if v == 1 {
                        roles_bits.set(i);
                    }
                }
                let res = run_pred_dfs(
                    &roles_bits,
                    &mut pval,
                    &mut ptrail,
                    &mut pqueue,
                    &mut pstack,
                    &mut clause_active,
                    hooks,
                );
                drop(roles_bits);
                hooks.release(role_words_bytes);
                if let Err(st) = res {
                    break st;
                }
            }
        }

        let mut resumed = false;
        while let Some((r, mark, phase)) = rstack.pop() {
            while rtrail.len() > mark {
                let u = rtrail.pop().unwrap();
                rval[u] = 0;
            }
            if phase == 0 {
                rstack.push((r, mark, 1));
                if assign_role(r, -1, &mut rval, &mut rtrail, &mut rqueue) {
                    match propagate_roles(&mut rval, &mut rtrail, &mut rqueue, hooks) {
                        Ok(true) => {
                            role_from = r + 1;
                            resumed = true;
                            break;
                        }
                        Ok(false) => {}
                        Err(st) => break 'roles st,
                    }
                }
            }
        }
        if !resumed {
            break RegionEnumStatus::Complete;
        }
    }
}

/// Enumerates all disjointness-pruned, upward-closed regions for `interface` and `told`,
/// invoking `emit` for each region. Returns `Complete` only when the full search space was
/// exhausted without hitting budget or stop.
#[cfg(test)]
pub(crate) fn enumerate_regions_pruned<F>(
    interface: &CountInterface,
    told: &CountTold,
    budget: CountBudget,
    hooks: &mut dyn SolveHooks,
    mut emit: F,
) -> RegionEnumStatus
where
    F: FnMut(RegionKey) -> bool,
{
    let mut tracker = HookTracker::new(hooks);
    let status = enumerate_regions_tracked(interface, told, budget, &mut tracker, |rk, tr| {
        let b = rk.heap_bytes();
        let ok = emit(rk);
        tr.release(b);
        if ok {
            Ok(())
        } else {
            Err(RegionEnumStatus::Stopped)
        }
    });
    drop(tracker);
    status
}

/// Enumerates all regions into a collected `Vec<RegionKey>`, pre-admitting every vector
/// growth and region bitset through `hooks`. On [`RegionEnumStatus::Complete`], returns
/// `(Complete, regions, retained_bytes)` with `retained_bytes` still charged on `hooks` so
/// the caller owns live buffer credit without any unbooked window.
pub(crate) fn enumerate_regions_collected(
    interface: &CountInterface,
    told: &CountTold,
    budget: CountBudget,
    hooks: &mut dyn SolveHooks,
) -> (RegionEnumStatus, Vec<RegionKey>, usize) {
    let mut tracker = HookTracker::new(hooks);
    let mut out: Vec<RegionKey> = Vec::new();
    let mut retained_elems = 0usize;
    let status = enumerate_regions_tracked(interface, told, budget, &mut tracker, |rk, tr| {
        let Some(old_cap_bytes) = admit_vec_push(&out, tr) else {
            return Err(RegionEnumStatus::Stopped);
        };
        let elem_bytes = rk.heap_bytes();
        out.push(rk);
        if old_cap_bytes > 0 {
            tr.release(old_cap_bytes);
        }
        retained_elems = retained_elems.saturating_add(elem_bytes);
        Ok(())
    });
    if status == RegionEnumStatus::Complete {
        let retained = out
            .capacity()
            .saturating_mul(size_of::<RegionKey>())
            .saturating_add(retained_elems);
        tracker.release_to(retained);
        let held = tracker.into_held();
        (status, out, held)
    } else {
        drop(out);
        drop(tracker);
        (status, Vec::new(), 0)
    }
}

/// Solves a local counted-successor ILP problem with column assumptions (`Zero` / `Positive`).
///
/// Exact row semantics:
/// `L <= sum_{sigma: r in sigma.roles, sigma |= F} x_sigma + sum_{distinct anchors a: r(x, a), a |= F} 1 <= U`.
///
/// Note: `solve_ilp_with_hooks` releases its internal `HookTracker` on drop; callers retaining
/// `CountPlan::counts` should pre-admit `problem.columns.len() * size_of::<u128>()`.
pub(crate) fn solve_count_plan(
    problem: &CountProblem,
    assumptions: &[(usize, ColumnAssumption)],
    budget: SolveBudget,
    hooks: &mut dyn SolveHooks,
) -> CountSolveStatus {
    let mut tracker = HookTracker::new(hooks);
    if tracker.poll(1) {
        return CountSolveStatus::Stopped;
    }

    let ncols = problem.columns.len();
    let status_bytes = ncols.saturating_mul(size_of::<u8>() + size_of::<usize>());
    if !tracker.take(status_bytes) {
        return CountSolveStatus::Stopped;
    }
    // 0 = free, 1 = Zero, 2 = Positive
    let mut col_state: Vec<u8> = vec![0; ncols];
    let mut scan_steps = 0usize;
    for &(ci, kind) in assumptions {
        scan_steps += 1;
        if scan_steps.is_multiple_of(32) && tracker.poll(1) {
            return CountSolveStatus::Stopped;
        }
        if ci >= ncols {
            continue;
        }
        let code = match kind {
            ColumnAssumption::Zero => 1,
            ColumnAssumption::Positive => 2,
        };
        if col_state[ci] != 0 && col_state[ci] != code {
            return CountSolveStatus::ProvedInfeasible;
        }
        col_state[ci] = code;
    }

    let mut col_to_var: Vec<usize> = vec![usize::MAX; ncols];
    let mut active_nvars = 0usize;
    for ci in 0..ncols {
        scan_steps += 1;
        if scan_steps.is_multiple_of(32) && tracker.poll(1) {
            return CountSolveStatus::Stopped;
        }
        if col_state[ci] != 1 {
            col_to_var[ci] = active_nvars;
            active_nvars += 1;
        }
    }

    let mut constraints: Vec<LinConstraint> = Vec::new();
    let mut vars_buf: Vec<usize> = Vec::new();
    if active_nvars > 0 {
        let vb = active_nvars.saturating_mul(size_of::<usize>());
        if !tracker.take(vb) {
            return CountSolveStatus::Stopped;
        }
        vars_buf.reserve_exact(active_nvars);
    }

    let push_unit_con = |cons: &mut Vec<LinConstraint>,
                         vars: &[usize],
                         sense: Sense,
                         rhs: u128,
                         tr: &mut HookTracker<'_>|
     -> bool {
        let terms_bytes = vars.len().saturating_mul(size_of::<(usize, i64)>());
        let Some(old_cap_bytes) = admit_vec_push(cons, tr) else {
            return false;
        };
        if !tr.take(terms_bytes) {
            return false;
        }
        let mut terms = Vec::with_capacity(vars.len());
        for (idx, &v) in vars.iter().enumerate() {
            if idx > 0 && idx.is_multiple_of(32) && tr.poll(1) {
                return false;
            }
            terms.push((v, 1i64));
        }
        cons.push(LinConstraint { terms, sense, rhs });
        if old_cap_bytes > 0 {
            tr.release(old_cap_bytes);
        }
        true
    };

    // Add `x_v >= 1` for every `Positive` column assumption.
    for ci in 0..ncols {
        scan_steps += 1;
        if scan_steps.is_multiple_of(32) && tracker.poll(1) {
            return CountSolveStatus::Stopped;
        }
        if col_state[ci] == 2 {
            let v = col_to_var[ci];
            if !push_unit_con(&mut constraints, &[v], Sense::Ge, 1, &mut tracker) {
                return CountSolveStatus::Stopped;
            }
        }
    }

    // Build exact linear rows after subtracting distinct matching anchor contributions.
    let mut row_steps = 0usize;
    for (ri, row) in problem.rows.iter().enumerate() {
        if ri.is_multiple_of(32) && tracker.poll(1) {
            return CountSolveStatus::Stopped;
        }
        let mut anchor_count = 0u128;
        for a in &problem.anchor_choices {
            row_steps += 1;
            if row_steps.is_multiple_of(32) && tracker.poll(1) {
                return CountSolveStatus::Stopped;
            }
            if a.matches_row(row) {
                anchor_count = anchor_count.saturating_add(1);
            }
        }
        let rem_max = match row.max {
            Some(u) => {
                if anchor_count > u {
                    return CountSolveStatus::ProvedInfeasible;
                }
                Some(u - anchor_count)
            }
            None => None,
        };
        let rem_min = row.min.saturating_sub(anchor_count);
        if let Some(rmax) = rem_max
            && rem_min > rmax
        {
            return CountSolveStatus::ProvedInfeasible;
        }

        vars_buf.clear();
        for (ci, col) in problem.columns.iter().enumerate() {
            row_steps += 1;
            if row_steps.is_multiple_of(32) && tracker.poll(1) {
                return CountSolveStatus::Stopped;
            }
            let v = col_to_var[ci];
            if v != usize::MAX && col.matches_row(row) {
                vars_buf.push(v);
            }
        }

        if vars_buf.is_empty() {
            if rem_min > 0 {
                return CountSolveStatus::ProvedInfeasible;
            }
            continue;
        }

        if Some(rem_min) == rem_max {
            if !push_unit_con(
                &mut constraints,
                &vars_buf,
                Sense::Eq,
                rem_min,
                &mut tracker,
            ) {
                return CountSolveStatus::Stopped;
            }
        } else {
            if rem_min > 0
                && !push_unit_con(
                    &mut constraints,
                    &vars_buf,
                    Sense::Ge,
                    rem_min,
                    &mut tracker,
                )
            {
                return CountSolveStatus::Stopped;
            }
            if let Some(rmax) = rem_max
                && !push_unit_con(&mut constraints, &vars_buf, Sense::Le, rmax, &mut tracker)
            {
                return CountSolveStatus::Stopped;
            }
        }
    }

    drop(vars_buf);
    if active_nvars == 0 {
        let out_bytes = ncols.saturating_mul(size_of::<u128>());
        if !tracker.take(out_bytes) {
            return CountSolveStatus::Stopped;
        }
        return CountSolveStatus::Witness(CountPlan {
            counts: vec![0; ncols],
        });
    }

    let ilp_res = solve_ilp_tracked(active_nvars, &constraints, budget, &mut tracker);
    drop(constraints);

    match ilp_res {
        IlpStatus::Sat(compact) => {
            let out_bytes = ncols.saturating_mul(size_of::<u128>());
            if !tracker.take(out_bytes) {
                return CountSolveStatus::Stopped;
            }
            let mut counts = vec![0u128; ncols];
            for ci in 0..ncols {
                let v = col_to_var[ci];
                if v != usize::MAX {
                    counts[ci] = compact[v];
                }
            }
            CountSolveStatus::Witness(CountPlan { counts })
        }
        IlpStatus::Unsat => CountSolveStatus::ProvedInfeasible,
        IlpStatus::Budget => CountSolveStatus::Budget,
        IlpStatus::Stopped => CountSolveStatus::Stopped,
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
    fn sparse_objectives_reuse_the_basis_and_meter_the_pivot_fallback() {
        #[derive(Default)]
        struct Ledger {
            live: usize,
            peak: usize,
            work: usize,
            cap: Option<usize>,
            stop: Option<usize>,
        }
        impl SolveHooks for Ledger {
            fn grow(&mut self, n: usize) -> bool {
                if self.cap.is_some_and(|cap| self.live + n > cap) {
                    return false;
                }
                self.live += n;
                self.peak = self.peak.max(self.live);
                true
            }
            fn release(&mut self, n: usize) {
                self.live = self.live.checked_sub(n).unwrap();
            }
            fn poll_work(&mut self, n: usize) -> bool {
                self.work += n;
                self.stop.is_some_and(|limit| self.work >= limit)
            }
        }
        // x_i + slack_i = i+1. The zero vector minimizes every positive sum.
        // Maximizing a sum requires one pivot per distinct variable.
        let n = 32;
        let tab = SimplexTableau {
            nvars: n,
            real_cols: 2 * n,
            basis: (n..2 * n).collect(),
            rows: (0..n)
                .map(|i| {
                    let mut row = vec![Rat::ZERO; 2 * n + 1];
                    row[i] = Rat::ONE;
                    row[i + n] = Rat::ONE;
                    row[2 * n] = Rat::from_i128((i + 1) as i128);
                    row
                })
                .collect(),
        };
        let solve = |sign, pivots, ledger: &mut Ledger| {
            let status = tab.minimize(&[0, 7, 7, 31], sign, pivots, &mut HookTracker::new(ledger));
            assert_eq!(ledger.live, 0);
            status
        };
        let mut sparse = Ledger::default();
        assert_eq!(solve(1, 0, &mut sparse), LpStatus::Optimal(Rat::ZERO));
        assert_eq!(
            sparse.peak,
            65 * size_of::<Rat>() + Rat::ONE.binop_scratch(&Rat::ONE)
        );
        assert_eq!(solve(-1, 2, &mut Ledger::default()), LpStatus::Budget);
        let mut fallback = Ledger::default();
        assert_eq!(
            solve(-1, 3, &mut fallback),
            LpStatus::Optimal(Rat::from_i128(-49))
        );
        assert_eq!(
            solve(
                -1,
                3,
                &mut Ledger {
                    cap: Some(sparse.peak),
                    ..Default::default()
                }
            ),
            LpStatus::Stopped
        );
        assert_eq!(
            solve(
                -1,
                3,
                &mut Ledger {
                    stop: Some(120),
                    ..Default::default()
                }
            ),
            LpStatus::Stopped
        );
        assert_eq!(
            solve(1, 0, &mut Ledger::default()),
            LpStatus::Optimal(Rat::ZERO)
        );
        eprintln!(
            "objective scratch: no pivot {} bytes / {} work, pivot fallback {} bytes / {} work",
            sparse.peak, sparse.work, fallback.peak, fallback.work
        );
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
        bg.role_disjoint.push(vec![(0, false), (1, false)]);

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
        bg.role_disjoint.push(vec![(3, false), (4, false)]);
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

    /// A member of many sets of two slots above many expressions: the index keeps the
    /// member once above each expression and each of its partners once, where a list of
    /// memberships for each expression held the square of the sets.
    #[test]
    fn card_ix_keeps_a_shared_disjoint_member_in_linear_space() {
        use crate::classify::index::{BOTTOM, TOP};
        use crate::classify::numeric::tests::{admit_add, admit_begin, admit_end, measure};

        const K: u32 = 2000;
        let card = CardAx {
            premises: vec![CardPremise {
                holder: 2,
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 2,
            }],
            ..CardAx::default()
        };
        let supers: Vec<Vec<Role>> = vec![vec![0]];
        let nom = FxHashSet::default();
        let rdis_ix = RoleDisjointIndex::build(
            &[],
            &supers,
            &[],
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        // `shared ⊓ other_i ⊑ ⊥` for every `i`, each conjunction a node told below bottom
        let shared: Ex = 10;
        let other = |i: u32| 100 + i;
        let conj = |i: u32| 100_000 + i;
        let told: Vec<(Ex, Ex)> = (0..K).map(|i| (conj(i), BOTTOM)).collect();
        let conjs: Vec<(Ex, Ex, Ex)> = (0..K).map(|i| (conj(i), shared, other(i))).collect();
        // a set of three slots beside them, one of two slots with the top class, and one
        // that names an expression twice
        let sets: Vec<Vec<Ex>> = vec![vec![20, 21, 22], vec![23, TOP], vec![24, 24]];

        // The build with its admissions counted: the answer, the peak of its
        // allocations, the most it admitted at once and what it allocated past them.
        let counted = |conjs: &[(Ex, Ex, Ex)]| {
            let mut held = 0usize;
            let mut most = 0usize;
            admit_begin();
            let (res, peak) = measure(|| {
                CardIx::build_admitted(
                    &card,
                    &supers,
                    &rdis_ix,
                    &[],
                    &told,
                    &sets,
                    &[],
                    conjs,
                    &[],
                    &nom,
                    64,
                    &mut |_| Ok::<(), ()>(()),
                    &mut |bytes, grow| {
                        if grow {
                            held = held.saturating_add(bytes);
                            most = most.max(held);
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
            let (built, retained) = res.unwrap();
            (built, retained, peak.peak, most, over)
        };
        // The same conjunctions with the top class in place of the shared operand name
        // no member, and their told subsumptions and projections take the same scratch,
        // part of which the build does not itemize. That build leaves the admission of
        // its seeds unused, which covers some of that scratch, so the two builds are
        // compared within a few bytes for each set. A list of memberships for each
        // expression would be megabytes apart.
        let plain: Vec<(Ex, Ex, Ex)> = (0..K).map(|i| (conj(i), TOP, other(i))).collect();
        let (without, _, _, _, over_without) = counted(&plain);
        assert!(without.filler_disj_tags.members_above(shared).is_empty());
        assert!(without.filler_disj_tags.members_above(other(0)).is_empty());
        let (built, retained, peak, most, over) = counted(&conjs);
        assert!(
            over <= over_without + K as usize * 16,
            "the members allocated {over} past their admissions, {over_without} without them"
        );
        // 2000 sets above 2000 conjunctions: a list for each expression holds four
        // million memberships, 32 MiB or 16 KiB for each set. The whole index with its
        // background tables stays under 2 KiB for each set, in what it allocates at
        // once, in what it admits, which no step releases before the end, and in what
        // it retains.
        let linear = K as usize * 2048;
        assert!(peak <= linear, "peak {peak} past {linear}");
        assert!(most <= linear, "admitted {most} past {linear}");
        assert!(retained <= linear, "retained {retained} past {linear}");

        let tags = &built.filler_disj_tags;
        let one = |e: Ex| {
            let ms = tags.members_above(e);
            assert_eq!(ms.len(), 1, "{e} is one member");
            ms[0]
        };
        let m_shared = one(shared);
        assert_eq!(tags.partners(m_shared).len(), K as usize);
        assert!(tags.partners(m_shared).is_sorted());
        for i in [0, 1, K / 2, K - 1] {
            let m_other = one(other(i));
            assert_eq!(tags.partners(m_other), [m_shared]);
            assert!(tags.partners(m_shared).binary_search(&m_other).is_ok());
            // the conjunction is below both members of its set and of no other set
            let below = tags.members_above(conj(i));
            assert_eq!(below.len(), 2);
            assert!(below.contains(&m_shared) && below.contains(&m_other));
            assert_eq!(tags.sets_up_to_two(&[m_other]), 1);
            assert_eq!(tags.sets_up_to_two(&[m_other, m_shared]), 2);
        }
        assert_eq!(tags.sets_up_to_two(&[]), 0);
        assert_eq!(tags.sets_up_to_two(&[m_shared]), 2);
        assert_eq!(tags.sets_up_to_two(&[one(other(0)), one(other(1))]), 2);
        // the set of three slots keeps its memberships, and its members have no partner
        let wide: Vec<(u32, u32)> = [20, 21, 22]
            .iter()
            .flat_map(|&e| tags.wide(one(e)).to_vec())
            .collect();
        assert_eq!(wide, [(0, 0), (0, 1), (0, 2)]);
        assert!(tags.partners(one(20)).is_empty());
        assert_eq!(tags.sets_up_to_two(&[one(20), one(21)]), 1);
        assert_eq!(tags.sets_up_to_two(&[one(20), one(other(0))]), 2);
        // the top class is no member, and its set still names the other slot
        assert!(tags.members_above(TOP).is_empty());
        assert!(tags.partners(one(23)).is_empty());
        assert_eq!(tags.sets_up_to_two(&[one(23)]), 1);
        // an expression in both slots of a set is its own partner in one set
        assert_eq!(tags.partners(one(24)), [one(24)]);
        assert_eq!(tags.sets_up_to_two(&[one(24)]), 1);
        // two builds of the same axioms compare equal, and a different one does not
        let build = |conjs: &[(Ex, Ex, Ex)]| {
            CardIx::build_admitted(
                &card,
                &supers,
                &rdis_ix,
                &[],
                &told,
                &sets,
                &[],
                conjs,
                &[],
                &nom,
                64,
                &mut |_| Ok::<(), ()>(()),
                &mut |_, _| Ok(()),
            )
            .unwrap()
            .0
        };
        let again = build(&conjs);
        assert!(
            built
                .equals_poll(&again, &mut |_| Ok::<(), ()>(()))
                .unwrap()
        );
        let fewer = build(&conjs[1..]);
        assert!(
            !built
                .equals_poll(&fewer, &mut |_| Ok::<(), ()>(()))
                .unwrap()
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

        let rdis_ix = RoleDisjointIndex::build(
            &[vec![(0, false), (1, false)]],
            &supers,
            &[],
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();

        // 1. Immediate refusal on first admission request must happen before ANY heap growth.
        let (res, peak_before_first) = measure(|| {
            CardIx::build_admitted(
                &card,
                &supers,
                &rdis_ix,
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

        // 2. Factored disjointness groups fit cleanly under 128 KiB (no 2 MiB quadratic
        //    role-pair blowup), and a tight cap below the linear role-superrole tables still
        //    refuses cleanly with zero unadmitted overrun.
        let loose_cap = 128 * 1024usize;
        let mut held = 0usize;
        admit_begin();
        let (ok_res, ok_peak) = measure(|| {
            CardIx::build_admitted(
                &card,
                &supers,
                &rdis_ix,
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
                        if next > loose_cap {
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
        let (_admitted_ok, over_ok) = admit_end();
        let (built, _) = ok_res.expect("factored groups must fit under 128 KiB cap");
        assert_eq!(built.bg.role_disjoint, vec![vec![(0, false), (1, false)]]);
        assert!(ok_peak.peak <= loose_cap);
        assert_eq!(over_ok, 0);

        let cap = 2 * 1024usize;
        let mut held = 0usize;
        admit_begin();
        let (capped_res, capped_peak) = measure(|| {
            CardIx::build_admitted(
                &card,
                &supers,
                &rdis_ix,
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
            "tight cap {cap} must refuse before exceeding budget"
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

    #[test]
    fn r3_p1_4_and_5_zero_live_deficit_at_grow_and_nonterminal_release() {
        use crate::classify::numeric::tests::{admit_add, admit_begin, admit_end, measure, sample};

        // Strict hooks that assert zero live-vs-booked overrun across EVERY allocation
        // (`admit_end`), EVERY `grow`, AND EVERY nonterminal `release`, matching the
        // R3 P1.4/P1.5 admission audit.
        struct StrictHooks {
            cap: Option<usize>,
            held: usize,
            peak: usize,
            grow_over: usize,
            nonterminal_release_over: usize,
        }
        impl SolveHooks for StrictHooks {
            fn grow(&mut self, bytes: usize) -> bool {
                let live = sample().live;
                self.grow_over = self.grow_over.max(live.saturating_sub(self.held));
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
                if self.held > 0 {
                    let live = sample().live;
                    self.nonterminal_release_over = self
                        .nonterminal_release_over
                        .max(live.saturating_sub(self.held));
                }
            }
            fn poll_work(&mut self, _: usize) -> bool {
                false
            }
        }

        // 1. ILP `u128::MAX` and `u128::MAX - 1` (R3 P1.5): zero unbooked limb/witness bytes.
        for delta in [0u128, 1u128] {
            let constraints = [[0, 1], [1, 2], [0, 2]]
                .map(|vars| LinConstraint::unit_sum(&vars, Sense::Eq, u128::MAX - delta));
            let mut hooks = StrictHooks {
                cap: None,
                held: 0,
                peak: 0,
                grow_over: 0,
                nonterminal_release_over: 0,
            };
            admit_begin();
            let ((), _) = measure(|| {
                let s = solve_ilp_with_hooks(3, &constraints, SolveBudget::default(), &mut hooks);
                drop(s);
            });
            let (_, over) = admit_end();
            assert_eq!(hooks.held, 0);
            assert_eq!(
                over, 0,
                "ILP delta={delta}: {over} live bytes exceeded admitted during solve"
            );
            assert_eq!(
                hooks.grow_over, 0,
                "ILP delta={delta}: {} live bytes exceeded held at grow",
                hooks.grow_over
            );
            assert_eq!(
                hooks.nonterminal_release_over, 0,
                "ILP delta={delta}: {} live bytes exceeded held at nonterminal release",
                hooks.nonterminal_release_over
            );
        }

        // 2. QCR 7-atom probe (128 regions) with `verify_overlaps = false` and `true` (R3 P1.4),
        //    both unbounded and capped at `[4096, 8192]`, AND through `solve_qcr_with_retained_hooks`
        //    keeping output buffers live across return before dropping and releasing!
        let mut cons = Vec::new();
        for a in 0..7u32 {
            cons.push(CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(a),
                kind: CardKind::Min,
                n: 100,
            });
        }
        cons.push(CardConstraint {
            role: 0,
            filler: FillerExpr::Top,
            kind: CardKind::Max,
            n: 100,
        });
        let bg = QcrBackground::default();
        let mut covered: Vec<SignedOverlap> = Vec::new();
        let mut next_ex = 100u32;
        for i in 0..7u32 {
            for j in (i + 1)..7u32 {
                covered.push((0, vec![i, j], Vec::new(), next_ex));
                next_ex += 1;
            }
        }
        for i in 0..7u32 {
            for j in (i + 1)..7u32 {
                for k in (j + 1)..7u32 {
                    covered.push((0, vec![i, j, k], Vec::new(), next_ex));
                    next_ex += 1;
                }
            }
        }

        for verify_overlaps in [false, true] {
            for cap in [None, Some(4096usize), Some(8192usize)] {
                let extra = QcrExtra {
                    covered_overlaps: Some(&covered),
                    verify_overlaps,
                    ..QcrExtra::default()
                };
                let mut hooks = StrictHooks {
                    cap,
                    held: 0,
                    peak: 0,
                    grow_over: 0,
                    nonterminal_release_over: 0,
                };
                admit_begin();
                let (_, measured) = measure(|| {
                    let (out, retained) = solve_qcr_with_retained_hooks(
                        &cons,
                        &[],
                        &bg,
                        SolveBudget::default(),
                        extra,
                        &mut hooks,
                    );
                    assert_eq!(hooks.held, retained);
                    assert!(
                        sample().live <= hooks.held,
                        "QCR verify_overlaps={verify_overlaps} cap={cap:?}: returned live {} > retained {}",
                        sample().live,
                        hooks.held
                    );
                    drop(out);
                    hooks.release(retained);
                    assert_eq!(sample().live, 0);
                });
                let (_, over) = admit_end();
                assert_eq!(hooks.held, 0);
                assert_eq!(
                    over, 0,
                    "QCR verify_overlaps={verify_overlaps} cap={cap:?}: {over} live bytes exceeded admitted"
                );
                assert_eq!(
                    hooks.grow_over, 0,
                    "QCR verify_overlaps={verify_overlaps} cap={cap:?}: {} live bytes exceeded held at grow",
                    hooks.grow_over
                );
                assert_eq!(
                    hooks.nonterminal_release_over, 0,
                    "QCR verify_overlaps={verify_overlaps} cap={cap:?}: {} live bytes exceeded held at nonterminal release",
                    hooks.nonterminal_release_over
                );
                if let Some(c) = cap {
                    assert!(
                        measured.peak <= c,
                        "QCR verify_overlaps={verify_overlaps} cap={c}: measured peak {} > cap",
                        measured.peak
                    );
                }
            }
        }
    }

    #[test]
    fn r3_p2_bounded_polling_inside_overlap_witness_graph_and_phase_one() {
        struct PollLimitHooks {
            limit: usize,
            polls: usize,
            held: usize,
        }
        impl SolveHooks for PollLimitHooks {
            fn grow(&mut self, bytes: usize) -> bool {
                self.held = self.held.saturating_add(bytes);
                true
            }
            fn release(&mut self, bytes: usize) {
                self.held = self.held.saturating_sub(bytes);
            }
            fn poll_work(&mut self, units: usize) -> bool {
                self.polls = self.polls.saturating_add(units);
                self.polls >= self.limit
            }
        }

        // 1. Wide Phase I tableau stops promptly mid-objective/compaction scan and releases all credit.
        let wide_cons: Vec<LinConstraint> = (0..24)
            .map(|i| LinConstraint::unit_sum(&[i, (i + 1) % 24], Sense::Eq, 10))
            .collect();
        let mut h_p1 = PollLimitHooks {
            limit: 4,
            polls: 0,
            held: 0,
        };
        assert_eq!(
            solve_ilp_with_hooks(24, &wide_cons, SolveBudget::default(), &mut h_p1),
            IlpStatus::Stopped
        );
        assert_eq!(h_p1.held, 0, "Phase I stop must release all held bytes");

        // 2. WitnessGraph chromatic / Hall traversal stops promptly and releases all credit.
        let mut wg = WitnessGraph::default();
        for i in 0..12 {
            wg.witnesses.push((0, FillerExpr::Atom(i % 4)));
        }
        for i in 0..12 {
            for j in (i + 1)..12 {
                if (i + j) % 2 == 1 {
                    wg.edges.push((i, j));
                }
            }
        }
        let cons = vec![CardConstraint {
            role: 0,
            filler: FillerExpr::Top,
            kind: CardKind::Max,
            n: 20,
        }];
        let mut h_wg = PollLimitHooks {
            limit: 6,
            polls: 0,
            held: 0,
        };
        let out_wg = solve_qcr_with_hooks(
            &cons,
            &[],
            &QcrBackground::default(),
            SolveBudget::default(),
            QcrExtra {
                witness_graph: Some(&wg),
                ..QcrExtra::default()
            },
            &mut h_wg,
        );
        assert!(matches!(
            out_wg,
            QcrOutcome::Sat {
                incomplete: Some(QcrIncomplete::Stopped),
                ..
            }
        ));
        assert_eq!(
            h_wg.held, 0,
            "WitnessGraph stop must release all held bytes"
        );
    }

    #[test]
    fn r4_p1_skewed_component_grouping_zero_deficit_and_cap_enforcement() {
        use crate::classify::numeric::tests::{admit_add, admit_begin, admit_end, measure, sample};

        struct StrictHooks {
            cap: Option<usize>,
            held: usize,
            peak: usize,
            grow_over: usize,
            nonterminal_release_over: usize,
        }
        impl SolveHooks for StrictHooks {
            fn grow(&mut self, bytes: usize) -> bool {
                let live = sample().live;
                self.grow_over = self.grow_over.max(live.saturating_sub(self.held));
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
                if self.held > 0 {
                    let live = sample().live;
                    self.nonterminal_release_over = self
                        .nonterminal_release_over
                        .max(live.saturating_sub(self.held));
                }
            }
            fn poll_work(&mut self, _: usize) -> bool {
                false
            }
        }

        let bg = QcrBackground::default();
        // Exercise skewed single-role premise & query groupings at powers-of-two+1 boundaries
        // (129 and 4,097), plus explicit tight caps matching the Round-4 admission probe.
        for &(n_cons, n_queries, tight_cap) in &[
            (129usize, 0usize, 2073usize),
            (129, 129, 4096),
            (4097, 0, 49_689),
            (4097, 129, 55_000),
        ] {
            let mut cons = Vec::with_capacity(n_cons);
            for i in 0..n_cons {
                cons.push(CardConstraint {
                    role: 0,
                    filler: FillerExpr::Atom((i % 2) as u32),
                    kind: CardKind::Min,
                    n: 10,
                });
            }
            let mut queries = Vec::with_capacity(n_queries);
            for i in 0..n_queries {
                queries.push(CardQuery::AtLeast {
                    role: if i % 4 == 0 { 1 } else { 0 },
                    filler: FillerExpr::Atom((i % 2) as u32),
                    n: 5,
                });
            }

            // First unbounded run to observe exact admitted peak and verify zero live deficit.
            let mut unb = StrictHooks {
                cap: None,
                held: 0,
                peak: 0,
                grow_over: 0,
                nonterminal_release_over: 0,
            };
            admit_begin();
            let (_, unb_measured) = measure(|| {
                let (out, retained) = solve_qcr_with_retained_hooks(
                    &cons,
                    &queries,
                    &bg,
                    SolveBudget::default(),
                    QcrExtra::default(),
                    &mut unb,
                );
                assert_eq!(unb.held, retained);
                assert!(sample().live <= unb.held);
                drop(out);
                unb.release(retained);
                assert_eq!(sample().live, 0);
            });
            let (_, unb_over) = admit_end();
            assert_eq!(unb.held, 0);
            assert_eq!(
                unb_over, 0,
                "skewed ({n_cons},{n_queries}) unbounded: {unb_over} live bytes exceeded admitted"
            );
            assert_eq!(
                unb.grow_over, 0,
                "skewed ({n_cons},{n_queries}) unbounded: grow deficit {}",
                unb.grow_over
            );
            assert_eq!(
                unb.nonterminal_release_over, 0,
                "skewed ({n_cons},{n_queries}) unbounded: nonterminal release deficit {}",
                unb.nonterminal_release_over
            );
            assert!(
                unb_measured.peak <= unb.peak,
                "skewed ({n_cons},{n_queries}) unbounded: peak {} > admitted peak {}",
                unb_measured.peak,
                unb.peak
            );

            // Capped runs: both the explicit tight cap (stopping mid-grouping) and full peak cap.
            for cap in [tight_cap, unb.peak] {
                let mut capped = StrictHooks {
                    cap: Some(cap),
                    held: 0,
                    peak: 0,
                    grow_over: 0,
                    nonterminal_release_over: 0,
                };
                admit_begin();
                let (_, measured) = measure(|| {
                    let (out, retained) = solve_qcr_with_retained_hooks(
                        &cons,
                        &queries,
                        &bg,
                        SolveBudget::default(),
                        QcrExtra::default(),
                        &mut capped,
                    );
                    assert_eq!(capped.held, retained);
                    assert!(sample().live <= capped.held);
                    drop(out);
                    capped.release(retained);
                    assert_eq!(sample().live, 0);
                });
                let (_, over) = admit_end();
                assert_eq!(capped.held, 0);
                assert_eq!(
                    over, 0,
                    "skewed ({n_cons},{n_queries}) cap={cap}: {over} live bytes exceeded admitted"
                );
                assert_eq!(
                    capped.grow_over, 0,
                    "skewed ({n_cons},{n_queries}) cap={cap}: grow deficit {}",
                    capped.grow_over
                );
                assert_eq!(
                    capped.nonterminal_release_over, 0,
                    "skewed ({n_cons},{n_queries}) cap={cap}: nonterminal release deficit {}",
                    capped.nonterminal_release_over
                );
                assert!(
                    measured.peak <= cap,
                    "skewed ({n_cons},{n_queries}) cap={cap}: live peak {} > cap",
                    measured.peak
                );
            }
        }
    }

    #[test]
    fn r4_p2_bounded_polling_compaction_copy_graph_and_signed_overlap() {
        struct PollLimitHooks {
            limit: usize,
            polls: usize,
            held: usize,
        }
        impl SolveHooks for PollLimitHooks {
            fn grow(&mut self, bytes: usize) -> bool {
                self.held = self.held.saturating_add(bytes);
                true
            }
            fn release(&mut self, bytes: usize) {
                self.held = self.held.saturating_sub(bytes);
            }
            fn poll_work(&mut self, units: usize) -> bool {
                self.polls = self.polls.saturating_add(units);
                self.polls >= self.limit
            }
        }

        // 1. Wide Phase I compaction row copy (`real_cols = 128`, 2 equality rows):
        //    Measure exact total polls of `SimplexTableau::phase_one`, then stop 1 poll before
        //    completion so cancellation fires inside the chunked row-copy loop itself.
        let wide_nvars = 128usize;
        let row0: Vec<usize> = (0..64).collect();
        let row1: Vec<usize> = (64..128).collect();
        let wide_cons = vec![
            LinConstraint::unit_sum(&row0, Sense::Eq, 10),
            LinConstraint::unit_sum(&row1, Sense::Eq, 10),
        ];
        let mut h_unb = PollLimitHooks {
            limit: usize::MAX,
            polls: 0,
            held: 0,
        };
        {
            let mut tr = HookTracker::new(&mut h_unb);
            let tab = SimplexTableau::phase_one(wide_nvars, &wide_cons, 1000, &mut tr);
            assert!(tab.is_ok(), "wide feasible LP must pass Phase I");
        }
        let total_p1_polls = h_unb.polls;
        assert!(
            total_p1_polls >= 10,
            "wide 128-col Phase I + compaction copy must poll across bounded chunks, got {total_p1_polls}"
        );
        // Stopping right inside the final chunked row-copy loop (`total_p1_polls - 1` and `- 2`).
        for cut in [total_p1_polls - 2, total_p1_polls - 1] {
            let mut h_cut = PollLimitHooks {
                limit: cut,
                polls: 0,
                held: 0,
            };
            {
                let mut tr = HookTracker::new(&mut h_cut);
                let res = SimplexTableau::phase_one(wide_nvars, &wide_cons, 1000, &mut tr);
                assert!(
                    matches!(res, Err(LpStatus::Stopped)),
                    "cut={cut}/{total_p1_polls}: expected Stopped inside compaction row copy"
                );
            }
            assert_eq!(
                h_cut.held, 0,
                "compaction row-copy stop must release all bytes"
            );
            assert_eq!(h_cut.polls, cut);
        }

        // 2. Witness-edge walk inside `related` (`for &(i, j) in &wg.edges`):
        //    With only 2 unrelated roles and 512 witness edges solely on role 0, first measure
        //    the 0-edge baseline `p_empty` (completes SAT cleanly). Then add 512 edges on role 0
        //    and cut at `p_empty + 3`: without the inner witness-edge poll this would finish SAT
        //    within `p_empty` polls instead of stopping inside `wg.edges`.
        let two_role_cons = vec![
            CardConstraint {
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Max,
                n: 100,
            },
            CardConstraint {
                role: 1,
                filler: FillerExpr::Top,
                kind: CardKind::Max,
                n: 100,
            },
        ];
        let mut wg_empty = WitnessGraph::default();
        for _ in 0..40usize {
            wg_empty.witnesses.push((0, FillerExpr::Top));
        }
        let mut h_empty = PollLimitHooks {
            limit: usize::MAX,
            polls: 0,
            held: 0,
        };
        let out_empty = solve_qcr_with_hooks(
            &two_role_cons,
            &[],
            &QcrBackground::default(),
            SolveBudget::default(),
            QcrExtra {
                witness_graph: Some(&wg_empty),
                ..QcrExtra::default()
            },
            &mut h_empty,
        );
        assert!(matches!(
            out_empty,
            QcrOutcome::Sat {
                incomplete: None,
                ..
            }
        ));
        let p_empty = h_empty.polls;

        let mut wg_edges = wg_empty;
        for i in 0..40usize {
            for j in (i + 1)..40usize {
                if wg_edges.edges.len() < 512 {
                    wg_edges.edges.push((i, j));
                }
            }
        }
        let cut_wg_walk = p_empty + 3;
        let mut h_walk = PollLimitHooks {
            limit: cut_wg_walk,
            polls: 0,
            held: 0,
        };
        let out_walk = solve_qcr_with_hooks(
            &two_role_cons,
            &[],
            &QcrBackground::default(),
            SolveBudget::default(),
            QcrExtra {
                witness_graph: Some(&wg_edges),
                ..QcrExtra::default()
            },
            &mut h_walk,
        );
        assert!(
            matches!(
                out_walk,
                QcrOutcome::Sat {
                    incomplete: Some(QcrIncomplete::Stopped),
                    ..
                }
            ),
            "expected Stopped inside witness-edge walk at cut={cut_wg_walk} (p_empty={p_empty})"
        );
        assert_eq!(h_walk.held, 0);
        assert_eq!(h_walk.polls, cut_wg_walk);

        // 3. Direct inner-loop stops for chromatic clique search, DSATUR coloring, and greedy
        //    list-coloring (both neighbor scan and zero-slot outer region scan).
        let k_dense = 40usize;
        let dense_adj: Vec<Vec<usize>> = (0..k_dense)
            .map(|u| (0..k_dense).filter(|&v| v != u).collect())
            .collect();
        let dense_deg: Vec<usize> = dense_adj.iter().map(Vec::len).collect();
        let dense_order: Vec<usize> = (0..k_dense).collect();

        // (3a) Clique search on `K_40`: `starts = 24` outer polls, so `limit = 30 > 24` can ONLY
        //      stop via the inner `for &m in &cur_clique` poll (disabling it returns `Some(40)`).
        let mut h_clique = PollLimitHooks {
            limit: 30,
            polls: 0,
            held: 0,
        };
        {
            let mut tr = HookTracker::new(&mut h_clique);
            let res = greedy_clique_lower_bound(k_dense, &dense_adj, &dense_order, &mut tr);
            assert!(
                res.is_none(),
                "limit=30 (>24 outer starts) must stop inside inner clique comparison loop"
            );
        }
        assert_eq!(h_clique.held, 0);
        assert_eq!(h_clique.polls, 30);

        // (3b) DSATUR greedy coloring on `K_40`: only `5` outer step polls (`step = 0,8,16,24,32`),
        //      so `limit = 10 > 5` can ONLY stop via the inner DSATUR neighbor/reset polls.
        let mut color = vec![usize::MAX; k_dense];
        let mut used_color = vec![false; k_dense];
        let mut h_dsatur = PollLimitHooks {
            limit: 10,
            polls: 0,
            held: 0,
        };
        {
            let mut tr = HookTracker::new(&mut h_dsatur);
            let res = dsatur_greedy_upper_bound(
                k_dense,
                &dense_adj,
                &dense_deg,
                &dense_order,
                &mut color,
                &mut used_color,
                &mut tr,
            );
            assert!(
                res.is_none(),
                "limit=10 (>5 outer steps) must stop inside inner DSATUR loops"
            );
        }
        assert_eq!(h_dsatur.held, 0);
        assert_eq!(h_dsatur.polls, 10);

        // (3c) Greedy list-coloring inner neighbor scan (`k=40`, 16 regions each).
        let node_vars: Vec<Vec<usize>> = (0..k_dense).map(|_| (0..16).collect()).collect();
        let sat_witness = vec![3u128; 16];
        let mut h_lc = PollLimitHooks {
            limit: 4,
            polls: 0,
            held: 0,
        };
        {
            let mut tr = HookTracker::new(&mut h_lc);
            let res = verify_witness_list_coloring(&dense_adj, &node_vars, &sat_witness, &mut tr);
            assert!(matches!(res, ColoringVerify::Stopped));
        }
        assert_eq!(h_lc.held, 0);
        assert_eq!(h_lc.polls, 4);

        // (3d) Greedy list-coloring zero-slot outer region scan: 2 isolated-edge vertices with
        //      256 allowed regions (`used_in_region == 0` on step 0); outer `step` loop polls only
        //      once (`step == 0`), so stopping at `limit = 10` proves the region loops poll.
        let sparse_adj = vec![vec![1], vec![0]];
        let wide_vars = vec![(0..256).collect::<Vec<_>>(), (0..256).collect::<Vec<_>>()];
        let wide_witness = vec![2u128; 256];
        let mut h_lc_wide = PollLimitHooks {
            limit: 10,
            polls: 0,
            held: 0,
        };
        {
            let mut tr = HookTracker::new(&mut h_lc_wide);
            let res = verify_witness_list_coloring(&sparse_adj, &wide_vars, &wide_witness, &mut tr);
            assert!(
                matches!(res, ColoringVerify::Stopped),
                "wide zero-slot allowed-region list must stop via inner region polling"
            );
        }
        assert_eq!(h_lc_wide.held, 0);
        assert_eq!(h_lc_wide.polls, 10);

        // 4. Signed-overlap per-literal inner scans (`local_disj` and `local_clauses` separately):
        //    Each case uses 4 atoms (`<= 16` regions => at most 2 outer `vi.is_multiple_of(8)`
        //    polls), empty `covered_overlaps`, and a witness supported solely on `{A0}` with
        //    `(A0, A3)` disjoint so `witness_uses_unchecked == false` (zero follow-up ILP polls!).
        //
        // (4a) Per-literal `local_disj` scan (0 `local_clauses`, 0 `local_subs` => 0 polls in
        //      `neg_relevant_mask` closure!): only 2 outer `vi` polls exist outside `local_disj`,
        //      so `limit = baseline + 5` can ONLY fire inside the per-literal `local_disj` loop!
        let ov_cons_small = vec![
            CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(0),
                kind: CardKind::Min,
                n: 10,
            },
            CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(1),
                kind: CardKind::Max,
                n: 10,
            },
            CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(2),
                kind: CardKind::Max,
                n: 10,
            },
            CardConstraint {
                role: 0,
                filler: FillerExpr::Atom(3),
                kind: CardKind::Max,
                n: 10,
            },
            CardConstraint {
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Max,
                n: 100,
            },
        ];
        let mut bg_disj = QcrBackground::default();
        for _ in 0..64usize {
            bg_disj.atom_disjoint.push(vec![0, 3]);
            bg_disj.atom_disjoint.push(vec![0, 1]);
            bg_disj.atom_disjoint.push(vec![0, 2]);
        }
        let mut h_disj_base = PollLimitHooks {
            limit: usize::MAX,
            polls: 0,
            held: 0,
        };
        let out_disj_base = solve_qcr_with_hooks(
            &ov_cons_small,
            &[],
            &bg_disj,
            SolveBudget::default(),
            QcrExtra {
                covered_overlaps: Some(&[]),
                verify_overlaps: false,
                ..QcrExtra::default()
            },
            &mut h_disj_base,
        );
        assert!(matches!(
            out_disj_base,
            QcrOutcome::Sat {
                incomplete: None,
                ..
            }
        ));
        let base_disj = h_disj_base.polls;

        let mut h_disj_full = PollLimitHooks {
            limit: usize::MAX,
            polls: 0,
            held: 0,
        };
        let out_disj_full = solve_qcr_with_hooks(
            &ov_cons_small,
            &[],
            &bg_disj,
            SolveBudget::default(),
            QcrExtra {
                covered_overlaps: Some(&[]),
                verify_overlaps: true,
                ..QcrExtra::default()
            },
            &mut h_disj_full,
        );
        assert!(matches!(
            out_disj_full,
            QcrOutcome::Sat {
                incomplete: None,
                ..
            }
        ));
        assert!(
            h_disj_full.polls > base_disj + 10,
            "per-literal local_disj scan must add >10 inner polls (base={base_disj}, full={})",
            h_disj_full.polls
        );
        let cut_disj = base_disj + 5;
        let mut h_disj_stop = PollLimitHooks {
            limit: cut_disj,
            polls: 0,
            held: 0,
        };
        let out_disj_stop = solve_qcr_with_hooks(
            &ov_cons_small,
            &[],
            &bg_disj,
            SolveBudget::default(),
            QcrExtra {
                covered_overlaps: Some(&[]),
                verify_overlaps: true,
                ..QcrExtra::default()
            },
            &mut h_disj_stop,
        );
        assert!(
            matches!(
                out_disj_stop,
                QcrOutcome::Sat {
                    incomplete: Some(QcrIncomplete::Stopped),
                    ..
                }
            ),
            "cut={cut_disj} (base={base_disj}) must stop inside per-literal local_disj scan"
        );
        assert_eq!(h_disj_stop.held, 0);
        assert_eq!(h_disj_stop.polls, cut_disj);

        // (4b) Per-literal `local_clauses` scan (0 `local_disj`, 0 `local_subs`, 64 negative
        //      clauses `[0, 1] -> ⊥`, `[0, 2] -> ⊥`, `[0, 3] -> ⊥`): `neg_relevant_mask` closure
        //      runs 1 pass over 192 clauses (= 6 polls) + 2 outer `vi` polls = 8 polls max without
        //      the per-literal `local_clauses` poll, so `limit = base + 12` can ONLY fire inside
        //      the per-literal `local_clauses` loop!
        let mut bg_cl = QcrBackground::default();
        for _ in 0..64usize {
            bg_cl.atom_clauses.push((vec![0, 1], Vec::new()));
            bg_cl.atom_clauses.push((vec![0, 2], Vec::new()));
            bg_cl.atom_clauses.push((vec![0, 3], Vec::new()));
        }
        let mut h_cl_base = PollLimitHooks {
            limit: usize::MAX,
            polls: 0,
            held: 0,
        };
        let out_cl_base = solve_qcr_with_hooks(
            &ov_cons_small,
            &[],
            &bg_cl,
            SolveBudget::default(),
            QcrExtra {
                covered_overlaps: Some(&[]),
                verify_overlaps: false,
                ..QcrExtra::default()
            },
            &mut h_cl_base,
        );
        assert!(matches!(
            out_cl_base,
            QcrOutcome::Sat {
                incomplete: None,
                ..
            }
        ));
        let base_cl = h_cl_base.polls;

        let mut h_cl_full = PollLimitHooks {
            limit: usize::MAX,
            polls: 0,
            held: 0,
        };
        let out_cl_full = solve_qcr_with_hooks(
            &ov_cons_small,
            &[],
            &bg_cl,
            SolveBudget::default(),
            QcrExtra {
                covered_overlaps: Some(&[]),
                verify_overlaps: true,
                ..QcrExtra::default()
            },
            &mut h_cl_full,
        );
        assert!(matches!(
            out_cl_full,
            QcrOutcome::Sat {
                incomplete: None,
                ..
            }
        ));
        assert!(
            h_cl_full.polls > base_cl + 20,
            "per-literal local_clauses scan must add >20 inner polls (base={base_cl}, full={})",
            h_cl_full.polls
        );
        let cut_cl = base_cl + 12;
        let mut h_cl_stop = PollLimitHooks {
            limit: cut_cl,
            polls: 0,
            held: 0,
        };
        let out_cl_stop = solve_qcr_with_hooks(
            &ov_cons_small,
            &[],
            &bg_cl,
            SolveBudget::default(),
            QcrExtra {
                covered_overlaps: Some(&[]),
                verify_overlaps: true,
                ..QcrExtra::default()
            },
            &mut h_cl_stop,
        );
        assert!(
            matches!(
                out_cl_stop,
                QcrOutcome::Sat {
                    incomplete: Some(QcrIncomplete::Stopped),
                    ..
                }
            ),
            "cut={cut_cl} (base={base_cl}) must stop inside per-literal local_clauses scan"
        );
        assert_eq!(h_cl_stop.held, 0);
        assert_eq!(h_cl_stop.polls, cut_cl);
    }

    #[test]
    fn same_compact_mins_poll_cancels_inside_single_wide_filler() {
        let width = super::super::index::POLL_CHANGED + 1024;
        let wide = FillerExpr::And((0..width as u32).map(FillerExpr::Atom).collect());
        let make_ix = |filler: FillerExpr| {
            let mut ix = CardIx::default();
            ix.premises.push(CardPremise {
                holder: 10,
                role: 0,
                filler,
                kind: CardKind::Min,
                n: 100,
            });
            ix.by_holder.insert(10, vec![0]);
            ix.compact_min_holders.insert(10);
            ix
        };
        let a = make_ix(wide.clone());
        let b = make_ix(wide);

        let mut full_ticks = 0usize;
        let eq = a
            .same_compact_mins_poll(&b, 64, &mut |n| -> Result<(), ()> {
                full_ticks += n;
                Ok(())
            })
            .expect("unbounded poll completes");
        assert!(eq);
        assert!(
            full_ticks > super::super::index::POLL_CHANGED,
            "single compact minimum with wide filler must debit > POLL_CHANGED ticks, got {full_ticks}"
        );

        let cap = super::super::index::POLL_CHANGED;
        let mut stop_ticks = 0usize;
        let stopped = a.same_compact_mins_poll(&b, 64, &mut |n| -> Result<(), ()> {
            stop_ticks += n;
            if stop_ticks >= cap { Err(()) } else { Ok(()) }
        });
        assert_eq!(stopped, Err(()));
        assert!(
            stop_ticks < full_ticks,
            "cancellation must stop inside the wide filler before full scan ({stop_ticks} vs {full_ticks})"
        );
    }

    #[test]
    fn equals_poll_cancels_inside_single_wide_vector_and_nested_filler() {
        let width = super::super::index::POLL_CHANGED + 1024;
        let cap = super::super::index::POLL_CHANGED;

        // 1. Single wide `bg.atom_disjoint` row with equal prefix longer than POLL_CHANGED.
        let mut a = CardIx::default();
        let mut b = CardIx::default();
        let mut row_a: Vec<u32> = (0..width as u32).collect();
        let mut row_b = row_a.clone();
        *row_b.last_mut().unwrap() = u32::MAX;
        a.bg.atom_disjoint.push(std::mem::take(&mut row_a));
        b.bg.atom_disjoint.push(row_b);

        let mut ticks = 0usize;
        let res = a.equals_poll(&b, &mut |n| -> Result<(), ()> {
            ticks += n;
            if ticks >= cap { Err(()) } else { Ok(()) }
        });
        assert_eq!(res, Err(()));
        assert!(
            ticks < width,
            "wide atom_disjoint row must cancel mid-row ({ticks} vs {width})"
        );

        // 2. Single `targets` row with wide `head` equal prefix longer than POLL_CHANGED.
        let mut ta = CardIx::default();
        let mut tb = CardIx::default();
        let head_a: Vec<Ex> = (0..width as Ex).collect();
        let mut head_b = head_a.clone();
        *head_b.last_mut().unwrap() = Ex::MAX;
        ta.targets.push(CardTarget {
            guard: None,
            query: CardQuery::AtLeast {
                role: 0,
                filler: FillerExpr::Top,
                n: 2,
            },
            head: head_a,
        });
        tb.targets.push(CardTarget {
            guard: None,
            query: CardQuery::AtLeast {
                role: 0,
                filler: FillerExpr::Top,
                n: 2,
            },
            head: head_b,
        });
        let mut t_ticks = 0usize;
        let t_res = ta.equals_poll(&tb, &mut |n| -> Result<(), ()> {
            t_ticks += n;
            if t_ticks >= cap { Err(()) } else { Ok(()) }
        });
        assert_eq!(t_res, Err(()));
        assert!(
            t_ticks < width,
            "wide target head must cancel mid-row ({t_ticks} vs {width})"
        );

        // 3. Single `universals` row with wide nested `FillerExpr::Or` equal prefix > POLL_CHANGED.
        let mut ua = CardIx::default();
        let mut ub = CardIx::default();
        let parts_a: Vec<FillerExpr> = (0..width as u32).map(FillerExpr::Atom).collect();
        let mut parts_b = parts_a.clone();
        *parts_b.last_mut().unwrap() = FillerExpr::Atom(u32::MAX);
        ua.universals
            .insert(7, (0, FillerExpr::Or(parts_a.into_boxed_slice())));
        ub.universals
            .insert(7, (0, FillerExpr::Or(parts_b.into_boxed_slice())));
        let mut u_ticks = 0usize;
        let u_res = ua.equals_poll(&ub, &mut |n| -> Result<(), ()> {
            u_ticks += n;
            if u_ticks >= cap { Err(()) } else { Ok(()) }
        });
        assert_eq!(u_res, Err(()));
        assert!(
            u_ticks < width,
            "wide universal filler must cancel mid-filler ({u_ticks} vs {width})"
        );
    }

    #[test]
    fn factored_qcr_self_disjoint_repeated_and_off_component_superroles() {
        // 1. Self-disjoint role via repeated member `[(3, true)]` inherited by role 0 (`0 ⊑ 3`).
        let mut bg_rep = QcrBackground::default();
        bg_rep.role_supers.insert(0, vec![0, 3]);
        bg_rep.role_supers.insert(3, vec![3]);
        bg_rep.role_disjoint.push(vec![(3, true)]);
        let cons_self = [CardConstraint {
            role: 0,
            filler: FillerExpr::Top,
            kind: CardKind::Min,
            n: 1,
        }];
        assert_eq!(
            solve_qcr(&cons_self, &[], &bg_rep, SolveBudget::default(), &|| false),
            QcrOutcome::Unsat,
            "role below a repeated disjointness group member is self-disjoint (empty)"
        );

        // 2. Self-disjoint role via two distinct off-component superroles in one group.
        let mut bg_two = QcrBackground::default();
        bg_two.role_supers.insert(0, vec![0, 10, 11]);
        bg_two.role_supers.insert(10, vec![10]);
        bg_two.role_supers.insert(11, vec![11]);
        bg_two
            .role_disjoint
            .push(vec![(10, false), (11, false), (12, false)]);
        assert_eq!(
            solve_qcr(&cons_self, &[], &bg_two, SolveBudget::default(), &|| false),
            QcrOutcome::Unsat,
            "role below two distinct members of one disjointness group is self-disjoint"
        );

        // 3. Wide-fan projection in CardIx::build_admitted: Disjoint(L, R) with 200 subroles
        //    under L and 200 under R keeps only the single projected group [(L, false), (R, false)]
        //    (no 200x200 quadratic base_rdis expansion).
        let l: Role = 400;
        let r: Role = 401;
        let top_r: Role = 402;
        let mut sup: Vec<Vec<Role>> = vec![Vec::new(); 403];
        for i in 0..200 as Role {
            sup[i as usize] = vec![i, l, top_r];
            sup[(200 + i) as usize] = vec![200 + i, r, top_r];
        }
        sup[l as usize] = vec![l, top_r];
        sup[r as usize] = vec![r, top_r];
        sup[top_r as usize] = vec![top_r];
        let rdis_ix = RoleDisjointIndex::build(
            &[vec![(l, false), (r, false)]],
            &sup,
            &[],
            &mut |_, _| Ok::<(), ()>(()),
            &mut |_| Ok::<(), ()>(()),
            &mut || (),
            &mut |_| Ok::<(), ()>(()),
            false,
        )
        .unwrap();
        let mut premises = Vec::new();
        for i in 0..200 as Role {
            premises.push(CardPremise {
                holder: 10 + i,
                role: i,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 2,
            });
            premises.push(CardPremise {
                holder: 210 + i,
                role: 200 + i,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 2,
            });
        }
        let card_ax = CardAx {
            premises,
            ..CardAx::default()
        };
        let (built, _) = CardIx::build_admitted(
            &card_ax,
            &sup,
            &rdis_ix,
            &vec![None; 403],
            &[],
            &[],
            &[],
            &[],
            &[],
            &FxHashSet::default(),
            1,
            &mut |_| Ok::<(), crate::classify::index::Halt>(()),
            &mut |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(built.bg.role_disjoint.len(), 1);
        assert_eq!(built.bg.role_disjoint[0], vec![(l, false), (r, false)]);
        // Verify QCR solver still detects disjointness between subrole 0 and subrole 200 via L/R.
        let qcr_cons = [
            CardConstraint {
                role: 0,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 5,
            },
            CardConstraint {
                role: 200,
                filler: FillerExpr::Top,
                kind: CardKind::Min,
                n: 5,
            },
            CardConstraint {
                role: top_r,
                filler: FillerExpr::Top,
                kind: CardKind::Max,
                n: 9,
            },
        ];
        assert_eq!(
            solve_qcr(&qcr_cons, &[], &built.bg, SolveBudget::default(), &|| false),
            QcrOutcome::Unsat
        );
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum RegionEventKind {
        Granted,
        Refused,
        Released,
        Cancelled,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct RegionEvent {
        kind: RegionEventKind,
        bytes: usize,
        held: usize,
        live: usize,
        reallocations: usize,
    }

    struct MeasuredRegionHooks {
        cap: usize,
        held: usize,
        peak: usize,
        events: Vec<RegionEvent>,
        cancel_after_grant: Option<usize>,
        cancel_armed: bool,
    }

    impl MeasuredRegionHooks {
        fn record(&mut self, kind: RegionEventKind, bytes: usize) {
            use crate::classify::numeric::tests::sample;

            let heap = sample();
            assert!(self.events.len() < self.events.capacity());
            self.events.push(RegionEvent {
                kind,
                bytes,
                held: self.held,
                live: heap.live,
                reallocations: heap.realloc_events,
            });
        }
    }

    impl SolveHooks for MeasuredRegionHooks {
        fn grow(&mut self, bytes: usize) -> bool {
            use crate::classify::numeric::tests::admit_add;

            if bytes > self.cap - self.held {
                self.record(RegionEventKind::Refused, bytes);
                return false;
            }
            self.record(RegionEventKind::Granted, bytes);
            self.held += bytes;
            self.peak = self.peak.max(self.held);
            admit_add(bytes as isize);
            if self.cancel_after_grant == Some(bytes) {
                self.cancel_armed = true;
            }
            true
        }

        fn release(&mut self, bytes: usize) {
            use crate::classify::numeric::tests::admit_add;

            self.held -= bytes;
            admit_add(-(bytes as isize));
            self.record(RegionEventKind::Released, bytes);
        }

        fn poll_work(&mut self, _: usize) -> bool {
            if self.cancel_armed {
                self.record(RegionEventKind::Cancelled, 0);
            }
            self.cancel_armed
        }
    }

    fn measured_counted_regions(
        interface: &CountInterface,
        told: &CountTold,
        cap: usize,
        cancel_after_grant: Option<usize>,
        expected: (RegionEnumStatus, usize),
    ) -> MeasuredRegionHooks {
        use crate::classify::numeric::tests::{admit_begin, admit_end, measure};

        let mut hooks = MeasuredRegionHooks {
            cap,
            held: 0,
            peak: 0,
            events: Vec::with_capacity(256),
            cancel_after_grant,
            cancel_armed: false,
        };
        admit_begin();
        let (outcome, heap) = measure(|| {
            let (status, regions, retained) =
                enumerate_regions_collected(interface, told, CountBudget::default(), &mut hooks);
            let len = regions.len();
            assert_eq!(retained, hooks.held);
            assert_eq!(
                retained,
                regions.capacity() * size_of::<RegionKey>()
                    + regions.iter().map(RegionKey::heap_bytes).sum::<usize>()
            );
            drop(regions);
            hooks.release(retained);
            (status, len)
        });
        let (_, deficit) = admit_end();
        assert_eq!(deficit, 0, "unbooked region memory at cap {cap}");
        assert!(heap.peak <= cap);
        assert_eq!(heap.live, 0);
        assert_eq!(hooks.held, 0);
        for event in &hooks.events {
            if event.kind == RegionEventKind::Released {
                assert!(
                    event.live <= event.held,
                    "credit released before deallocation: {event:?}"
                );
            }
        }
        assert_eq!(outcome, expected);
        hooks
    }

    fn region_admission_interface(role_sup: Vec<Vec<usize>>, preds: Vec<u32>) -> CountInterface {
        CountInterface {
            roles: (0..role_sup.len() as u32).collect(),
            role_disjoint: vec![Vec::new(); role_sup.len()],
            role_sup,
            preds,
            rows: Vec::new(),
            observers: Vec::new(),
            role_clauses: Vec::new(),
            forced_false_anon: Vec::new(),
            forced_true_anon: Vec::new(),
            anchors: Vec::new(),
        }
    }

    #[test]
    fn counted_regions_admit_bitsets_and_posting_capacity_before_allocation() {
        for (role_sup, preds, clauses, expected) in [
            (vec![vec![0]], vec![], vec![], 1),
            (vec![vec![0]], vec![0, 1], vec![], 4),
            (
                vec![vec![0, 1], vec![1], vec![2]],
                vec![0, 1],
                vec![vec![(0, true)]],
                10,
            ),
        ] {
            let interface = region_admission_interface(role_sup, preds);
            let told = CountTold {
                clauses,
                ..CountTold::default()
            };
            let run =
                |cap, expected| measured_counted_regions(&interface, &told, cap, None, expected);
            let complete = (RegionEnumStatus::Complete, expected);
            let peak = run(usize::MAX, complete).peak;
            run(peak, complete);
            run(peak - 1, (RegionEnumStatus::Stopped, 0));
        }
    }

    #[test]
    fn counted_regions_keep_collected_credit_on_backtrack_cancel() {
        let interface = region_admission_interface(vec![vec![0]], vec![]);
        let column_bytes = 4 * size_of::<RegionKey>();
        let result = measured_counted_regions(
            &interface,
            &CountTold::default(),
            usize::MAX,
            Some(column_bytes),
            (RegionEnumStatus::Stopped, 0),
        );
        let collected = result
            .events
            .iter()
            .find(|e| e.kind == RegionEventKind::Granted && e.bytes == column_bytes)
            .expect("the collector must request its first output buffer");
        let cancelled = result
            .events
            .iter()
            .find(|e| e.kind == RegionEventKind::Cancelled)
            .expect("cancellation must be polled after the first region entered the collector");
        // The next poll is on the negative role branch. The temporary role mask has been
        // dropped and the collector still holds its buffer and the cloned region mask.
        assert_eq!(
            cancelled.live,
            collected.live + column_bytes - size_of::<u64>()
        );
        assert_eq!(cancelled.held, cancelled.live);
    }

    #[test]
    fn counted_region_posting_replacements_hold_old_credit_and_honor_refusal() {
        let role_sup = std::iter::once(vec![0])
            .chain((1..=5).map(|role| vec![0, role]))
            .collect();
        let old_bytes = size_of::<[usize; 4]>();
        let new_bytes = size_of::<[usize; 8]>();
        for (interface, told, expected) in [
            (
                region_admission_interface(role_sup, vec![]),
                CountTold::default(),
                32,
            ),
            (
                region_admission_interface(vec![vec![0]], vec![0]),
                CountTold {
                    clauses: vec![vec![(0, true)]; 5],
                    ..CountTold::default()
                },
                1,
            ),
        ] {
            // Each case grows exactly one setup posting list from four to eight entries of
            // capacity. Keeping the types in separate cases identifies the rejected request.
            let complete = measured_counted_regions(
                &interface,
                &told,
                usize::MAX,
                None,
                (RegionEnumStatus::Complete, expected),
            );
            let first = complete
                .events
                .iter()
                .position(|e| e.kind == RegionEventKind::Granted && e.bytes == old_bytes)
                .expect("the posting must begin with a four-entry buffer");
            let initial = complete.events[first];
            let replacement = complete.events[first + 1];
            let release = complete.events[first + 2];
            assert_eq!(replacement.kind, RegionEventKind::Granted);
            assert_eq!(replacement.bytes, new_bytes);
            assert_eq!(replacement.held, initial.held + old_bytes);
            assert_eq!(replacement.live, initial.live + old_bytes);
            assert_eq!(release.kind, RegionEventKind::Released);
            assert_eq!(release.bytes, old_bytes);
            assert_eq!(release.held, replacement.held + new_bytes - old_bytes);
            assert_eq!(release.live, replacement.live + new_bytes - old_bytes);
            assert_eq!(release.reallocations, replacement.reallocations + 1);

            let refused = measured_counted_regions(
                &interface,
                &told,
                replacement.held + new_bytes - 1,
                None,
                (RegionEnumStatus::Stopped, 0),
            );
            assert_eq!(refused.events[..=first], complete.events[..=first]);
            assert_eq!(
                refused.events[first + 1],
                RegionEvent {
                    kind: RegionEventKind::Refused,
                    ..replacement
                }
            );
            assert!(refused.events[first + 2..].iter().all(|e| {
                e.kind == RegionEventKind::Released && e.reallocations == replacement.reallocations
            }));
        }
    }

    #[test]
    fn enumerate_67_disjoint_fillers_yields_exact_68_signatures_and_honors_budget_and_stop() {
        let n = 67usize;
        let interface = CountInterface {
            roles: vec![0],
            role_sup: vec![vec![0]],
            role_disjoint: vec![vec![]],
            preds: (0..n as u32).collect(),
            rows: vec![],
            observers: vec![],
            role_clauses: vec![],
            forced_false_anon: vec![],
            forced_true_anon: vec![],
            anchors: vec![],
        };
        let mut pred_disj_groups = vec![Vec::new(); n];
        let mut group_members = Vec::with_capacity(n);
        for (i, slot) in pred_disj_groups.iter_mut().enumerate().take(n) {
            slot.push((0, i as u32));
            group_members.push((i, i as u32));
        }
        let told = CountTold {
            implies: vec![Vec::new(); n],
            implied_by: vec![Vec::new(); n],
            disjoint: vec![Vec::new(); n],
            pred_disj_groups,
            disj_group_members: vec![group_members],
            unsat: vec![false; n],
            clauses: vec![],
        };

        let mut hooks = StopHooks(&|| false);
        let mut regions = Vec::new();
        let status = enumerate_regions_pruned(
            &interface,
            &told,
            CountBudget::default(),
            &mut hooks,
            |rk| {
                regions.push(rk);
                true
            },
        );
        assert_eq!(status, RegionEnumStatus::Complete);
        assert_eq!(regions.len(), 68);
        // Exactly 67 single-positive regions (including bit 66 > 63!) and 1 all-negative region.
        let mut pos_counts = vec![0usize; n];
        let mut all_neg = 0usize;
        for r in &regions {
            let ones: Vec<usize> = r.positive.iter_ones().collect();
            if ones.is_empty() {
                all_neg += 1;
            } else {
                assert_eq!(ones.len(), 1);
                pos_counts[ones[0]] += 1;
            }
            for p in 0..n {
                assert_ne!(r.positive.get(p), r.negative.get(p));
            }
        }
        assert_eq!(all_neg, 1);
        assert!(pos_counts.iter().all(|&c| c == 1));

        // Tiny budget returns Budget instead of Complete.
        let mut tiny_hooks = StopHooks(&|| false);
        let mut tiny_regions = Vec::new();
        let tiny_budget = CountBudget {
            max_regions: 10,
            ..CountBudget::default()
        };
        let tiny_status =
            enumerate_regions_pruned(&interface, &told, tiny_budget, &mut tiny_hooks, |rk| {
                tiny_regions.push(rk);
                true
            });
        assert_eq!(tiny_status, RegionEnumStatus::Budget);
        assert_eq!(tiny_regions.len(), 10);

        // Injected stop returns Stopped and releases all held bytes.
        struct MemStopHooks {
            limit: usize,
            held: usize,
            polls_left: usize,
        }
        impl SolveHooks for MemStopHooks {
            fn grow(&mut self, bytes: usize) -> bool {
                if self.held.saturating_add(bytes) > self.limit {
                    return false;
                }
                self.held += bytes;
                true
            }
            fn release(&mut self, bytes: usize) {
                self.held = self.held.saturating_sub(bytes);
            }
            fn poll_work(&mut self, units: usize) -> bool {
                let u = units.max(1);
                if self.polls_left < u {
                    self.polls_left = 0;
                    return true;
                }
                self.polls_left -= u;
                false
            }
        }
        let mut work_stop = MemStopHooks {
            limit: usize::MAX,
            held: 0,
            polls_left: 5,
        };
        let (st_work, cols_work, ret_work) =
            enumerate_regions_collected(&interface, &told, CountBudget::default(), &mut work_stop);
        assert_eq!(st_work, RegionEnumStatus::Stopped);
        assert!(cols_work.is_empty());
        assert_eq!(ret_work, 0);
        assert_eq!(work_stop.held, 0);

        let mut mem_stop = MemStopHooks {
            limit: 64,
            held: 0,
            polls_left: usize::MAX,
        };
        let (st_mem, cols_mem, ret_mem) =
            enumerate_regions_collected(&interface, &told, CountBudget::default(), &mut mem_stop);
        assert_eq!(st_mem, RegionEnumStatus::Stopped);
        assert!(cols_mem.is_empty());
        assert_eq!(ret_mem, 0);
        assert_eq!(mem_stop.held, 0);
    }

    #[test]
    fn solve_count_plan_u32_max_plus_one_and_anchor_subtraction() {
        let mut r0 = WordSet::new(1);
        r0.set(0);
        let mut p0 = WordSet::new(1);
        p0.set(0);
        let n0 = WordSet::new(1);
        let col = RegionKey {
            roles: r0.clone(),
            positive: p0.clone(),
            negative: n0.clone(),
        };
        let over_u32 = u128::from(u32::MAX) + 1;
        let problem = CountProblem {
            columns: vec![col.clone()],
            rows: vec![CountRow {
                role: 0,
                filler: Some((0, true)),
                min: over_u32,
                max: None,
            }],
            anchor_choices: vec![],
        };
        let mut hooks = StopHooks(&|| false);
        let res = solve_count_plan(&problem, &[], SolveBudget::default(), &mut hooks);
        assert_eq!(
            res,
            CountSolveStatus::Witness(CountPlan {
                counts: vec![over_u32]
            })
        );

        // Adding `max = u32::MAX` makes it infeasible.
        let problem_unsat = CountProblem {
            columns: vec![col.clone()],
            rows: vec![CountRow {
                role: 0,
                filler: Some((0, true)),
                min: over_u32,
                max: Some(u128::from(u32::MAX)),
            }],
            anchor_choices: vec![],
        };
        assert_eq!(
            solve_count_plan(&problem_unsat, &[], SolveBudget::default(), &mut hooks),
            CountSolveStatus::ProvedInfeasible
        );

        // Anchor subtracts 1 from both min and max: `= 2 r.F` with 1 anchor leaves `x_0 = 1`.
        let problem_anchor = CountProblem {
            columns: vec![col],
            rows: vec![CountRow {
                role: 0,
                filler: Some((0, true)),
                min: 2,
                max: Some(2),
            }],
            anchor_choices: vec![AnchorChoice {
                rep: 7,
                roles: r0,
                positive: p0,
                negative: n0,
            }],
        };
        assert_eq!(
            solve_count_plan(&problem_anchor, &[], SolveBudget::default(), &mut hooks),
            CountSolveStatus::Witness(CountPlan { counts: vec![1] })
        );
    }

    #[test]
    fn bounded_inner_loop_polling_cancels_inside_clause_scan_and_anchor_row_build() {
        struct CancelAfterHooks {
            cancel_on_call: usize,
            poll_calls: usize,
            live: usize,
        }
        impl SolveHooks for CancelAfterHooks {
            fn grow(&mut self, bytes: usize) -> bool {
                self.live = self.live.saturating_add(bytes);
                true
            }
            fn release(&mut self, bytes: usize) {
                self.live = self.live.saturating_sub(bytes);
            }
            fn poll_work(&mut self, _units: usize) -> bool {
                self.poll_calls += 1;
                self.poll_calls >= self.cancel_on_call
            }
        }

        // 1. Trigger cancellation AFTER entering `propagate_preds` clause-occurrence / literal
        // scanning (`pred_clauses[p]` & `lits` loop) with wide clauses touching predicate 0.
        let npreds = 40;
        let mut clauses = Vec::new();
        for k in 0..80 {
            let mut lits = Vec::with_capacity(npreds);
            lits.push((0, false));
            for p in 1..npreds {
                lits.push((p, (p + k) % 2 == 0));
            }
            clauses.push(lits);
        }
        // Unit clause forcing predicate 0 = true so `propagate_preds` scans all 80 wide clauses.
        clauses.push(vec![(0, true)]);

        let iface = CountInterface {
            roles: vec![0],
            role_sup: vec![vec![0]],
            role_disjoint: vec![vec![]],
            preds: (0..npreds as u32).collect(),
            rows: vec![],
            observers: vec![],
            role_clauses: vec![],
            forced_false_anon: vec![],
            forced_true_anon: vec![],
            anchors: vec![],
        };
        let told = CountTold {
            implies: vec![vec![]; npreds],
            implied_by: vec![vec![]; npreds],
            disjoint: vec![vec![]; npreds],
            pred_disj_groups: vec![vec![]; npreds],
            disj_group_members: vec![],
            unsat: vec![false; npreds],
            clauses,
        };

        // Measure how many polls occur before entering `propagate_preds` vs full completion:
        // setup builds `pred_clauses` over ~3200 literals (~100 polls), then `propagate_preds`
        // scans `pred_clauses[0]` & literals. Cancel just past setup + first propagation batch.
        let mut probe = CancelAfterHooks {
            cancel_on_call: usize::MAX,
            poll_calls: 0,
            live: 0,
        };
        let tiny_budget = CountBudget {
            max_regions: 1,
            ..CountBudget::default()
        };
        let _ = enumerate_regions_pruned(&iface, &told, tiny_budget, &mut probe, |_| true);
        let setup_plus_prop_polls = probe.poll_calls;
        assert!(
            setup_plus_prop_polls > 105,
            "expected bounded inner polling during setup and clause literal scanning, got {setup_plus_prop_polls}"
        );
        assert_eq!(probe.live, 0);

        // Cancel strictly inside the clause/literal scan inner loop (well before full completion).
        let cut = setup_plus_prop_polls.saturating_sub(20).max(105);
        let mut cancel_clause = CancelAfterHooks {
            cancel_on_call: cut,
            poll_calls: 0,
            live: 0,
        };
        let st = enumerate_regions_pruned(&iface, &told, tiny_budget, &mut cancel_clause, |_| true);
        assert_eq!(st, RegionEnumStatus::Stopped);
        assert_eq!(cancel_clause.poll_calls, cut);
        assert_eq!(cancel_clause.live, 0);

        // 2. Trigger cancellation AFTER entering `solve_count_plan`'s single-row anchor scan loop.
        let mut r0 = WordSet::new(1);
        r0.set(0);
        let p0 = WordSet::new(0);
        let n0 = WordSet::new(0);
        let col = RegionKey {
            roles: r0.clone(),
            positive: p0.clone(),
            negative: n0.clone(),
        };
        let anchors: Vec<AnchorChoice> = (0..500u32)
            .map(|rep| AnchorChoice {
                rep,
                roles: r0.clone(),
                positive: p0.clone(),
                negative: n0.clone(),
            })
            .collect();
        let problem = CountProblem {
            columns: vec![col.clone()],
            rows: vec![CountRow {
                role: 0,
                filler: None,
                min: 1,
                max: Some(1000),
            }],
            anchor_choices: anchors,
        };
        // Poll 1: entry; Poll 2: outer row 0 entry; Poll 3: inside anchor loop at anchor #32!
        let mut cancel_anchor = CancelAfterHooks {
            cancel_on_call: 3,
            poll_calls: 0,
            live: 0,
        };
        let st2 = solve_count_plan(&problem, &[], SolveBudget::default(), &mut cancel_anchor);
        assert_eq!(st2, CountSolveStatus::Stopped);
        assert_eq!(cancel_anchor.poll_calls, 3);
        assert_eq!(cancel_anchor.live, 0);

        // 3. Trigger cancellation inside `run_pred_dfs`'s clause-activation scan over many
        // told + role clauses (polling every 32 clauses).
        let n_act_clauses = 256usize;
        let act_told = CountTold {
            implies: vec![vec![]; 2],
            implied_by: vec![vec![]; 2],
            disjoint: vec![vec![]; 2],
            pred_disj_groups: vec![vec![]; 2],
            disj_group_members: vec![],
            unsat: vec![false; 2],
            clauses: vec![vec![(0, true), (1, true)]; n_act_clauses],
        };
        let act_iface = CountInterface {
            roles: vec![0],
            role_sup: vec![vec![0]],
            role_disjoint: vec![vec![]],
            preds: vec![0, 1],
            rows: vec![],
            observers: vec![],
            role_clauses: vec![
                CountRoleClause {
                    role: 0,
                    literals: vec![(0, true), (1, false)],
                };
                n_act_clauses
            ],
            forced_false_anon: vec![],
            forced_true_anon: vec![],
            anchors: vec![],
        };
        let mut probe_act = CancelAfterHooks {
            cancel_on_call: usize::MAX,
            poll_calls: 0,
            live: 0,
        };
        let _ =
            enumerate_regions_pruned(&act_iface, &act_told, tiny_budget, &mut probe_act, |_| true);
        assert!(
            probe_act.poll_calls >= 45,
            "expected polls across setup + 512 clause activations + init, got {}",
            probe_act.poll_calls
        );
        assert_eq!(probe_act.live, 0);
        // Setup iterates 1024 literals (~32 polls); clause activation adds 16 more polls
        // across told and role clauses before init runs. Cancel mid-activation!
        let act_cut = 38usize;
        let mut cancel_act = CancelAfterHooks {
            cancel_on_call: act_cut,
            poll_calls: 0,
            live: 0,
        };
        let st3 =
            enumerate_regions_pruned(&act_iface, &act_told, tiny_budget, &mut cancel_act, |_| {
                true
            });
        assert_eq!(st3, RegionEnumStatus::Stopped);
        assert_eq!(cancel_act.poll_calls, act_cut);
        assert_eq!(cancel_act.live, 0);

        // 4. Trigger cancellation inside `solve_count_plan`'s `terms` column-copy loop when
        // one row matches many columns (`push_unit_con` polls every 32 columns).
        let many_cols = vec![col; 256];
        let wide_row_problem = CountProblem {
            columns: many_cols,
            rows: vec![CountRow {
                role: 0,
                filler: None,
                min: 1,
                max: Some(10),
            }],
            anchor_choices: vec![],
        };
        let mut probe_wide = CancelAfterHooks {
            cancel_on_call: usize::MAX,
            poll_calls: 0,
            live: 0,
        };
        let _ = solve_count_plan(
            &wide_row_problem,
            &[],
            SolveBudget::default(),
            &mut probe_wide,
        );
        // Entry(1) + col_to_var(8) + positive-scan(8) + row0(1) + col-match(8) = 26 polls
        // before `push_unit_con` copies 256 terms (7 polls per Ge/Le row copy).
        assert!(
            probe_wide.poll_calls >= 38,
            "expected polls inside ILP row terms copy loop, got {}",
            probe_wide.poll_calls
        );
        assert_eq!(probe_wide.live, 0);
        let terms_cut = 30usize;
        let mut cancel_terms = CancelAfterHooks {
            cancel_on_call: terms_cut,
            poll_calls: 0,
            live: 0,
        };
        let st4 = solve_count_plan(
            &wide_row_problem,
            &[],
            SolveBudget::default(),
            &mut cancel_terms,
        );
        assert_eq!(st4, CountSolveStatus::Stopped);
        assert_eq!(cancel_terms.poll_calls, terms_cut);
        assert_eq!(cancel_terms.live, 0);
    }
}
