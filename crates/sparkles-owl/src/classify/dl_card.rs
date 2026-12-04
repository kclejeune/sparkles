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

    /// Exact floor as `ExactInt` (for non-negative values, fits in `u128` when bounded).
    fn floor_int(&self) -> ExactInt {
        if self.is_int() {
            return self.num.clone();
        }
        let (q, r) = self.num.div_rem_pos(&self.den);
        if r.is_neg() {
            &q - &ExactInt::ONE
        } else {
            q
        }
    }

    /// Exact ceil as `ExactInt`.
    fn ceil_int(&self) -> ExactInt {
        if self.is_int() {
            return self.num.clone();
        }
        let (q, r) = self.num.div_rem_pos(&self.den);
        if r.is_pos() {
            &q + &ExactInt::ONE
        } else {
            q
        }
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
        let frac = self - &Rat {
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

const PIVOT_POLL_INTERVAL: usize = 32;

impl SimplexTableau {
    /// Builds and solves Phase I to obtain a basic feasible solution for `constraints`.
    fn phase_one(
        nvars: usize,
        constraints: &[LinConstraint],
        max_pivots: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<Self, LpStatus> {
        if stop() {
            return Err(LpStatus::Stopped);
        }
        // Filter out trivially satisfied empty constraints and catch trivial clashes.
        let mut active: Vec<&LinConstraint> = Vec::with_capacity(constraints.len());
        for c in constraints {
            if c.terms.is_empty() {
                let holds = match c.sense {
                    Sense::Le => true, // 0 <= rhs (rhs is u128 >= 0)
                    Sense::Ge | Sense::Eq => c.rhs == 0,
                };
                if !holds {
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
        let real_cols = nvars + slack_cols;
        let total_cols = real_cols + art_cols;
        let width = total_cols + 1;

        let mut rows = vec![vec![Rat::ZERO; width]; m];
        let mut basis = vec![0usize; m];
        let mut next_slack = nvars;
        let mut next_art = real_cols;

        for (i, c) in active.iter().enumerate() {
            for &(v, coeff) in &c.terms {
                debug_assert!(v < nvars);
                rows[i][v] = Rat::from_i128(i128::from(coeff));
            }
            rows[i][total_cols] = Rat::from_u128(c.rhs);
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
        let mut obj = vec![Rat::ZERO; width];
        for slot in &mut obj[real_cols..total_cols] {
            *slot = Rat::ONE;
        }
        // Eliminate basic artificial variables from the Phase I objective row.
        for (i, &b) in basis.iter().enumerate() {
            if b >= real_cols {
                for (oc, rc) in obj.iter_mut().zip(rows[i].iter()) {
                    if !rc.is_zero() {
                        *oc = &*oc - rc;
                    }
                }
            }
        }

        // Run Bland's simplex on Phase I.
        let status = Self::simplex_loop(
            &mut rows,
            &mut basis,
            &mut obj,
            total_cols,
            max_pivots,
            stop,
        );
        match status {
            SimplexLoop::Optimal => {}
            SimplexLoop::Unbounded => {
                // Sum of non-negative artificials is bounded below by 0.
                unreachable!("Phase I objective cannot be unbounded below");
            }
            SimplexLoop::Budget => return Err(LpStatus::Budget),
            SimplexLoop::Stopped => return Err(LpStatus::Stopped),
        }

        // w* = -obj[total_cols]. Feasible iff w* == 0 (i.e. obj[total_cols] == 0).
        if !obj[total_cols].is_zero() {
            return Err(LpStatus::Infeasible);
        }

        // Drive any remaining degenerate artificial variables (with RHS == 0) out of the basis.
        let mut keep_row = vec![true; m];
        for i in 0..m {
            if basis[i] >= real_cols {
                if let Some(enter) = (0..real_cols).find(|&c| !rows[i][c].is_zero()) {
                    Self::pivot(&mut rows, None, &mut basis, i, enter);
                } else {
                    // Redundant row `0 = 0` over real columns.
                    keep_row[i] = false;
                }
            }
        }

        // Compact out artificial columns and redundant rows.
        let mut clean_rows = Vec::with_capacity(m);
        let mut clean_basis = Vec::with_capacity(m);
        for (i, row) in rows.into_iter().enumerate() {
            if !keep_row[i] {
                continue;
            }
            let mut r = Vec::with_capacity(real_cols + 1);
            r.extend_from_slice(&row[..real_cols]);
            r.push(row[total_cols].clone());
            clean_rows.push(r);
            clean_basis.push(basis[i]);
        }

        Ok(Self {
            nvars,
            real_cols,
            rows: clean_rows,
            basis: clean_basis,
        })
    }

    fn pivot(
        rows: &mut [Vec<Rat>],
        obj: Option<&mut [Rat]>,
        basis: &mut [usize],
        pivot_row: usize,
        pivot_col: usize,
    ) {
        let pval = rows[pivot_row][pivot_col].clone();
        debug_assert!(!pval.is_zero());
        if pval != Rat::ONE {
            for cell in &mut rows[pivot_row] {
                if !cell.is_zero() {
                    *cell = &*cell / &pval;
                }
            }
        }
        let width = rows[pivot_row].len();
        let prow = rows[pivot_row].clone();
        for (i, row) in rows.iter_mut().enumerate() {
            if i == pivot_row {
                continue;
            }
            let factor = row[pivot_col].clone();
            if factor.is_zero() {
                continue;
            }
            for c in 0..width {
                if !prow[c].is_zero() {
                    let delta = &factor * &prow[c];
                    row[c] = &row[c] - &delta;
                }
            }
            row[pivot_col] = Rat::ZERO;
        }
        if let Some(obj_row) = obj {
            let factor = obj_row[pivot_col].clone();
            if !factor.is_zero() {
                for c in 0..width {
                    if !prow[c].is_zero() {
                        let delta = &factor * &prow[c];
                        obj_row[c] = &obj_row[c] - &delta;
                    }
                }
                obj_row[pivot_col] = Rat::ZERO;
            }
        }
        basis[pivot_row] = pivot_col;
    }

    fn simplex_loop(
        rows: &mut [Vec<Rat>],
        basis: &mut [usize],
        obj: &mut [Rat],
        ncols: usize,
        max_pivots: usize,
        stop: &dyn Fn() -> bool,
    ) -> SimplexLoop {
        for piv in 0..max_pivots {
            if piv.is_multiple_of(PIVOT_POLL_INTERVAL) && stop() {
                return SimplexLoop::Stopped;
            }
            // Bland's rule: first column with strictly negative reduced cost.
            let Some(enter) = (0..ncols).find(|&c| obj[c].is_neg()) else {
                return SimplexLoop::Optimal;
            };
            // Minimum ratio test with Bland's tie-break (smallest basic variable index).
            let mut best: Option<(usize, Rat)> = None;
            for (i, row) in rows.iter().enumerate() {
                if !row[enter].is_pos() {
                    continue;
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
                    best = Some((i, ratio));
                }
            }
            let Some((leave, _)) = best else {
                return SimplexLoop::Unbounded;
            };
            Self::pivot(rows, Some(obj), basis, leave, enter);
        }
        SimplexLoop::Budget
    }

    /// Reads the current primal solution for the structural variables `0..nvars`.
    fn current_solution(&self) -> Vec<Rat> {
        let mut sol = vec![Rat::ZERO; self.nvars];
        for (i, &b) in self.basis.iter().enumerate() {
            if b < self.nvars {
                sol[b] = self.rows[i][self.real_cols].clone();
            }
        }
        sol
    }

    /// Runs Phase II minimization of `sum_{(v, c) in objective} c * x_v` starting from a clone
    /// of this feasible tableau (leaving `self` intact for repeated queries).
    fn minimize(
        &self,
        objective: &[(usize, i64)],
        max_pivots: usize,
        stop: &dyn Fn() -> bool,
    ) -> LpStatus {
        if stop() {
            return LpStatus::Stopped;
        }
        if self.rows.is_empty() {
            // Unconstrained non-negative variables: unbounded if any coeff < 0, else 0.
            if objective.iter().any(|&(_, c)| c < 0) {
                return LpStatus::Unbounded;
            }
            return LpStatus::Optimal(Rat::ZERO);
        }
        let width = self.real_cols + 1;
        let mut rows = self.rows.clone();
        let mut basis = self.basis.clone();
        let mut obj = vec![Rat::ZERO; width];
        for &(v, c) in objective {
            debug_assert!(v < self.nvars);
            obj[v] = &obj[v] + &Rat::from_i128(i128::from(c));
        }
        // Eliminate basic variables from the objective row.
        for (i, &b) in basis.iter().enumerate() {
            let factor = obj[b].clone();
            if !factor.is_zero() {
                for (oc, rc) in obj.iter_mut().zip(rows[i].iter()) {
                    if !rc.is_zero() {
                        let delta = &factor * rc;
                        *oc = &*oc - &delta;
                    }
                }
                obj[b] = Rat::ZERO;
            }
        }

        match Self::simplex_loop(
            &mut rows,
            &mut basis,
            &mut obj,
            self.real_cols,
            max_pivots,
            stop,
        ) {
            SimplexLoop::Optimal => {
                let value = -&obj[self.real_cols];
                LpStatus::Optimal(value)
            }
            SimplexLoop::Unbounded => LpStatus::Unbounded,
            SimplexLoop::Budget => LpStatus::Budget,
            SimplexLoop::Stopped => LpStatus::Stopped,
        }
    }
}

enum SimplexLoop {
    Optimal,
    Unbounded,
    Budget,
    Stopped,
}

/// Fast presolve for unit-coefficient (0-1) and general non-negative integer constraints.
/// Returns `Some(false)` on immediate contradiction, `Some(true)` if trivially feasible,
/// or `None` when simplex is needed.
fn quick_presolve(nvars: usize, constraints: &[LinConstraint]) -> Option<bool> {
    let mut lb = vec![0u128; nvars];
    let mut ub = vec![u128::MAX; nvars];

    // Single-variable and zero-RHS upper-bound propagation.
    for _pass in 0..4 {
        let mut changed = false;
        for c in constraints {
            if c.terms.is_empty() {
                let holds = match c.sense {
                    Sense::Le => true,
                    Sense::Ge | Sense::Eq => c.rhs == 0,
                };
                if !holds {
                    return Some(false);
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
                        return Some(false);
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
                        return Some(false);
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
                        return Some(false);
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
                return Some(false);
            }
        }
        if !changed {
            break;
        }
    }
    None
}

/// Decides whether the non-negative integer linear system has a solution using
/// exact Phase I Simplex + Branch-and-Bound over fractional variables.
pub(crate) fn solve_ilp(
    nvars: usize,
    constraints: &[LinConstraint],
    budget: SolveBudget,
    stop: &dyn Fn() -> bool,
) -> IlpStatus {
    if stop() {
        return IlpStatus::Stopped;
    }
    if let Some(sat) = quick_presolve(nvars, constraints) {
        return if sat {
            IlpStatus::Sat(vec![0; nvars])
        } else {
            IlpStatus::Unsat
        };
    }

    let mut nodes_left = budget.max_bb_nodes.max(1);
    let mut stack: Vec<Vec<LinConstraint>> = vec![constraints.to_vec()];
    let mut hit_budget = false;

    while let Some(cur) = stack.pop() {
        if stop() {
            return IlpStatus::Stopped;
        }
        if nodes_left == 0 {
            hit_budget = true;
            break;
        }
        nodes_left -= 1;

        if let Some(false) = quick_presolve(nvars, &cur) {
            continue;
        }

        let tab = match SimplexTableau::phase_one(nvars, &cur, budget.max_pivots, stop) {
            Ok(tab) => tab,
            Err(LpStatus::Infeasible) => continue,
            Err(LpStatus::Stopped) => return IlpStatus::Stopped,
            Err(LpStatus::Budget) => {
                hit_budget = true;
                continue;
            }
            Err(LpStatus::Optimal(_) | LpStatus::Unbounded) => unreachable!(),
        };

        let sol = tab.current_solution();
        // Find the most fractional variable (closest to 0.5).
        let mut best_frac: Option<(usize, Rat)> = None;
        for (v, val) in sol.iter().enumerate() {
            if !val.is_int() {
                let d = val.frac_distance();
                if best_frac.as_ref().is_none_or(|(_, bd)| d > *bd) {
                    best_frac = Some((v, d));
                }
            }
        }

        let Some((branch_var, _)) = best_frac else {
            // Every variable is a non-negative integer!
            let mut int_sol = Vec::with_capacity(nvars);
            for val in &sol {
                let Some(u) = val.floor_u128() else {
                    return IlpStatus::Budget;
                };
                int_sol.push(u);
            }
            return IlpStatus::Sat(int_sol);
        };

        let Some(fl) = sol[branch_var].floor_u128() else {
            hit_budget = true;
            continue;
        };
        let Some(ce) = sol[branch_var].ceil_u128() else {
            hit_budget = true;
            continue;
        };

        let mut right = cur.clone();
        right.push(LinConstraint {
            terms: vec![(branch_var, 1)],
            sense: Sense::Ge,
            rhs: ce,
        });
        let mut left = cur;
        left.push(LinConstraint {
            terms: vec![(branch_var, 1)],
            sense: Sense::Le,
            rhs: fl,
        });
        stack.push(right);
        stack.push(left);
    }

    if hit_budget {
        IlpStatus::Budget
    } else {
        IlpStatus::Unsat
    }
}

/// Computes the exact LP minimum of `sum_{v in vars} x_v` over `tab`.
/// Returns `Some(ceil(min))` if feasible and bounded, `None` on budget/stop.
fn lp_min_unit_sum(
    tab: &SimplexTableau,
    vars: &[usize],
    max_pivots: usize,
    stop: &dyn Fn() -> bool,
) -> Option<u128> {
    if vars.is_empty() {
        return Some(0);
    }
    let obj: Vec<(usize, i64)> = vars.iter().map(|&v| (v, 1)).collect();
    match tab.minimize(&obj, max_pivots, stop) {
        LpStatus::Optimal(value) => {
            if value.is_neg() {
                Some(0)
            } else {
                value.ceil_u128()
            }
        }
        LpStatus::Unbounded => Some(0),
        LpStatus::Infeasible | LpStatus::Budget | LpStatus::Stopped => None,
    }
}

/// Computes the exact LP maximum of `sum_{v in vars} x_v` over `tab`.
/// Returns `Some(Some(floor(max)))` if finite, `Some(None)` if unbounded above, `None` on budget/stop.
fn lp_max_unit_sum(
    tab: &SimplexTableau,
    vars: &[usize],
    max_pivots: usize,
    stop: &dyn Fn() -> bool,
) -> Option<Option<u128>> {
    if vars.is_empty() {
        return Some(Some(0));
    }
    let obj: Vec<(usize, i64)> = vars.iter().map(|&v| (v, -1)).collect();
    match tab.minimize(&obj, max_pivots, stop) {
        LpStatus::Optimal(value) => {
            let max_val = -&value;
            if max_val.is_neg() {
                Some(Some(0))
            } else {
                max_val.floor_u128().map(Some)
            }
        }
        LpStatus::Unbounded => Some(None),
        LpStatus::Infeasible | LpStatus::Budget | LpStatus::Stopped => None,
    }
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
}

/// Result of solving a local QCR system at a context / node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QcrOutcome {
    /// The active cardinality constraints are unsatisfiable (clash / `⊥`).
    Unsat,
    /// Satisfiable; contains the indices (into `queries`) of all queries proven entailed.
    Sat { entailed: Vec<usize> },
    /// Solver exceeded region, role, atom, pivot, or B&B budget, or was stopped.
    Unknown,
}

/// Solves a local system of qualified cardinality restrictions over disjoint Venn regions.
///
/// Partitions active constraints into connected role components so independent roles never
/// multiply each other's region counts.
pub(crate) fn solve_qcr(
    constraints: &[CardConstraint],
    queries: &[CardQuery],
    bg: &QcrBackground,
    budget: SolveBudget,
    stop: &dyn Fn() -> bool,
) -> QcrOutcome {
    if stop() {
        return QcrOutcome::Unknown;
    }
    if constraints.is_empty() {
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
        return QcrOutcome::Sat { entailed };
    }

    // Collect all roles present in constraints.
    let mut active_roles: Vec<Role> = constraints.iter().map(|c| c.role).collect();
    active_roles.sort_unstable();
    active_roles.dedup();

    // Build connected components over active roles linked by subrole or disjointness.
    let mut role_to_comp: FxHashMap<Role, usize> = FxHashMap::default();
    let mut comp_roles: Vec<Vec<Role>> = Vec::new();

    // Map each active role to its closed superroles.
    let supers_of = |r: Role| -> &[Role] {
        bg.role_supers
            .get(&r)
            .map(Vec::as_slice)
            .unwrap_or_else(|| &[])
    };

    let related = |a: Role, b: Role| -> bool {
        if a == b {
            return true;
        }
        let sa = supers_of(a);
        let sb = supers_of(b);
        if sa.binary_search(&b).is_ok() || sb.binary_search(&a).is_ok() {
            return true;
        }
        // Two roles sharing a common superrole or a disjointness constraint can interact.
        for &s in sa {
            if sb.binary_search(&s).is_ok() {
                return true;
            }
        }
        bg.role_disjoint
            .iter()
            .any(|&(x, y)| (x == a && y == b) || (x == b && y == a))
    };

    for &r in &active_roles {
        if role_to_comp.contains_key(&r) {
            continue;
        }
        let cid = comp_roles.len();
        let mut stack = vec![r];
        let mut members = Vec::new();
        role_to_comp.insert(r, cid);
        while let Some(u) = stack.pop() {
            members.push(u);
            for &v in &active_roles {
                if !role_to_comp.contains_key(&v) && related(u, v) {
                    role_to_comp.insert(v, cid);
                    stack.push(v);
                }
            }
        }
        members.sort_unstable();
        comp_roles.push(members);
    }

    // Group constraints and queries by component.
    let ncomp = comp_roles.len();
    let mut comp_cons: Vec<Vec<&CardConstraint>> = vec![Vec::new(); ncomp];
    for c in constraints {
        let cid = role_to_comp[&c.role];
        comp_cons[cid].push(c);
    }
    let mut comp_queries: Vec<Vec<(usize, &CardQuery)>> = vec![Vec::new(); ncomp];
    let mut unmatched_queries: Vec<usize> = Vec::new();
    for (qi, q) in queries.iter().enumerate() {
        let qr = q.role();
        if let Some(&cid) = role_to_comp.get(&qr) {
            comp_queries[cid].push((qi, q));
        } else {
            // Query role might be a superrole of a role in a component (e.g. `≥10 s.B` implies `≥10 r.B` for `s ⊑ r`).
            let mut target_cid = None;
            for (cid, members) in comp_roles.iter().enumerate() {
                if members.iter().any(|&m| related(m, qr)) {
                    target_cid = Some(cid);
                    break;
                }
            }
            if let Some(cid) = target_cid {
                comp_queries[cid].push((qi, q));
            } else {
                unmatched_queries.push(qi);
            }
        }
    }

    let mut all_entailed = Vec::new();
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

    let mut any_unknown = false;
    for cid in 0..ncomp {
        if stop() {
            return QcrOutcome::Unknown;
        }
        let mut roles = comp_roles[cid].clone();
        // Include any query roles attached to this component.
        for &(_, q) in &comp_queries[cid] {
            if roles.binary_search(&q.role()).is_err() {
                roles.push(q.role());
                roles.sort_unstable();
            }
        }
        match solve_component(&roles, &comp_cons[cid], &comp_queries[cid], bg, budget, stop) {
            QcrOutcome::Unsat => return QcrOutcome::Unsat,
            QcrOutcome::Sat { entailed } => all_entailed.extend(entailed),
            QcrOutcome::Unknown => any_unknown = true,
        }
    }

    if any_unknown && all_entailed.is_empty() {
        QcrOutcome::Unknown
    } else {
        all_entailed.sort_unstable();
        all_entailed.dedup();
        QcrOutcome::Sat {
            entailed: all_entailed,
        }
    }
}

fn solve_component(
    roles: &[Role],
    cons: &[&CardConstraint],
    queries: &[(usize, &CardQuery)],
    bg: &QcrBackground,
    budget: SolveBudget,
    stop: &dyn Fn() -> bool,
) -> QcrOutcome {
    if roles.len() > budget.max_roles.min(63) {
        return QcrOutcome::Unknown;
    }
    let nr = roles.len();
    let role_idx: FxHashMap<Role, usize> = roles.iter().enumerate().map(|(i, &r)| (r, i)).collect();

    // Upward closure bitmasks within `roles`.
    let mut role_up = vec![0u64; nr];
    for (i, &r) in roles.iter().enumerate() {
        role_up[i] = 1u64 << i;
        if let Some(sups) = bg.role_supers.get(&r) {
            for &s in sups {
                if let Some(&j) = role_idx.get(&s) {
                    role_up[i] |= 1u64 << j;
                }
            }
        }
    }
    // Transitive closure on local bitmasks.
    loop {
        let mut changed = false;
        for i in 0..nr {
            let mut m = role_up[i];
            for (j, &up_j) in role_up.iter().enumerate() {
                if (m >> j) & 1 != 0 {
                    m |= up_j;
                }
            }
            if m != role_up[i] {
                role_up[i] = m;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Disjoint role pairs within `roles`.
    let mut local_rdis: Vec<(usize, usize)> = Vec::new();
    for &(a, b) in &bg.role_disjoint {
        if let (Some(&ia), Some(&ib)) = (role_idx.get(&a), role_idx.get(&b)) {
            local_rdis.push((ia, ib));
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
    for m in 1u64..(1u64 << nr) {
        if m.is_multiple_of(256) && stop() {
            return QcrOutcome::Unknown;
        }
        if rec_roles(m) {
            role_masks.push(m);
            if role_masks.len() > budget.max_regions {
                return QcrOutcome::Unknown;
            }
        }
    }

    // Collect relevant ranges for roles in this component.
    let mut comp_ranges: Vec<(usize, &FillerExpr)> = Vec::new();
    for (rr, expr) in &bg.role_ranges {
        if let Some(&ri) = role_idx.get(rr) {
            comp_ranges.push((ri, expr));
        } else {
            // Check if any role in `roles` is a subrole of `rr`.
            for (ri, &r) in roles.iter().enumerate() {
                if bg
                    .role_supers
                    .get(&r)
                    .is_some_and(|sups| sups.binary_search(rr).is_ok())
                {
                    comp_ranges.push((ri, expr));
                }
            }
        }
    }

    // Collect all concept atoms appearing in constraints, ranges, and queries.
    let mut atoms: Vec<u32> = Vec::new();
    for c in cons {
        c.filler.collect_atoms(&mut atoms);
    }
    for &(_, expr) in &comp_ranges {
        expr.collect_atoms(&mut atoms);
    }
    for &(_, q) in queries {
        q.filler().collect_atoms(&mut atoms);
    }
    atoms.sort_unstable();
    atoms.dedup();
    if atoms.len() > budget.max_atoms.min(63) {
        // If queries alone pushed atom count over budget, solve clash-only without query atoms first.
        let mut core_atoms: Vec<u32> = Vec::new();
        for c in cons {
            c.filler.collect_atoms(&mut core_atoms);
        }
        for &(_, expr) in &comp_ranges {
            expr.collect_atoms(&mut core_atoms);
        }
        core_atoms.sort_unstable();
        core_atoms.dedup();
        if core_atoms.len() > budget.max_atoms.min(63) {
            return QcrOutcome::Unknown;
        }
        // Solve clash-only without queries.
        return solve_component_with_atoms(
            roles,
            &role_idx,
            &role_masks,
            &comp_ranges,
            &core_atoms,
            cons,
            &[],
            bg,
            budget,
            stop,
        );
    }

    solve_component_with_atoms(
        roles,
        &role_idx,
        &role_masks,
        &comp_ranges,
        &atoms,
        cons,
        queries,
        bg,
        budget,
        stop,
    )
}

#[allow(clippy::too_many_arguments)]
fn solve_component_with_atoms(
    _roles: &[Role],
    role_idx: &FxHashMap<Role, usize>,
    role_masks: &[u64],
    comp_ranges: &[(usize, &FillerExpr)],
    atoms: &[u32],
    cons: &[&CardConstraint],
    queries: &[(usize, &CardQuery)],
    bg: &QcrBackground,
    budget: SolveBudget,
    stop: &dyn Fn() -> bool,
) -> QcrOutcome {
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
    let mut local_clauses: Vec<(u64, u64)> = Vec::new();
    for (body, head) in &bg.atom_clauses {
        // Only keep clauses whose body and head atoms all lie inside `atoms`
        // (soundness: a clause with an untracked head atom cannot forbid a local assignment).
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

    // Enumerate valid concept truth assignments with early pruning.
    let mut concept_masks: Vec<u64> = Vec::new();
    if !enumerate_concept_masks(
        na,
        &local_subs,
        &local_disj,
        &local_clauses,
        budget.max_regions,
        stop,
        &mut concept_masks,
    ) {
        return QcrOutcome::Unknown;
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
    for &rm in role_masks {
        for &cm in &concept_masks {
            // Check role ranges: if role `ri` is in `rm`, range `expr` must hold on `cm`.
            let range_ok = comp_ranges
                .iter()
                .all(|&(ri, expr)| (rm >> ri) & 1 == 0 || expr.eval(&atom_to_bit, cm));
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
            regions.push((rm, cm));
            if regions.len() > budget.max_regions {
                return QcrOutcome::Unknown;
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
    // bounds on identical variable sets into a single `Sense::Eq` row (e.g. `=n R.C`).
    let mut bounds_by_vars: FxHashMap<Vec<usize>, (u128, u128)> = FxHashMap::default();
    let mut var_order: Vec<Vec<usize>> = Vec::with_capacity(cons.len() + bg.atom_caps.len());
    for c in cons {
        if c.kind == CardKind::Max && c.n == 0 {
            // Already enforced by pruning zeroed regions above.
            continue;
        }
        let vars = matching_vars(c.role, &c.filler);
        match c.kind {
            CardKind::Min => {
                if c.n == 0 {
                    continue;
                }
                if vars.is_empty() {
                    return QcrOutcome::Unsat;
                }
                let entry = bounds_by_vars.entry(vars.clone()).or_insert_with(|| {
                    var_order.push(vars);
                    (0, u128::MAX)
                });
                entry.0 = entry.0.max(u128::from(c.n));
            }
            CardKind::Max => {
                if vars.is_empty() {
                    continue;
                }
                let entry = bounds_by_vars.entry(vars.clone()).or_insert_with(|| {
                    var_order.push(vars);
                    (0, u128::MAX)
                });
                entry.1 = entry.1.min(u128::from(c.n));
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
            if !vars.is_empty() {
                let entry = bounds_by_vars.entry(vars.clone()).or_insert_with(|| {
                    var_order.push(vars);
                    (0, u128::MAX)
                });
                entry.1 = entry.1.min(u128::from(cap));
            }
        }
    }

    let mut lin_cons: Vec<LinConstraint> = Vec::with_capacity(var_order.len() * 2);
    for vars in var_order {
        let (lb, ub) = bounds_by_vars[&vars];
        if lb > ub {
            return QcrOutcome::Unsat;
        }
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

    // 1. Check exact integer feasibility (clash detection).
    match solve_ilp(nvars, &lin_cons, budget, stop) {
        IlpStatus::Unsat => return QcrOutcome::Unsat,
        IlpStatus::Sat(_) => {}
        IlpStatus::Budget | IlpStatus::Stopped => return QcrOutcome::Unknown,
    }

    // 2. If there are no queries to evaluate, we are done!
    if queries.is_empty() {
        return QcrOutcome::Sat {
            entailed: Vec::new(),
        };
    }

    // Build a single Phase I simplex tableau once and reuse it for all LP min/max queries.
    let tab = match SimplexTableau::phase_one(nvars, &lin_cons, budget.max_pivots, stop) {
        Ok(t) => t,
        Err(LpStatus::Infeasible) => return QcrOutcome::Unsat,
        Err(_) => return QcrOutcome::Unknown,
    };

    let mut entailed = Vec::new();
    for &(qi, q) in queries {
        if stop() {
            break;
        }
        let vars = matching_vars(q.role(), q.filler());
        let holds = match *q {
            CardQuery::AtLeast { n: 0, .. } => true,
            CardQuery::AtLeast { n, .. } => {
                let target = u128::from(n);
                let lp_lb = lp_min_unit_sum(&tab, &vars, budget.max_pivots, stop);
                if lp_lb.is_some_and(|lb| lb >= target) {
                    true
                } else {
                    // Check exact ILP entailment if LP lower bound is close or integer gap exists:
                    // `sum(vars) >= n` is entailed iff adding `sum(vars) <= n - 1` is ILP-UNSAT.
                    // Only run ILP check when LP lower bound is within 1 of target (integrality gap).
                    if lp_lb.is_some_and(|lb| lb + 1 >= target) {
                        let mut check = lin_cons.clone();
                        check.push(LinConstraint::unit_sum(&vars, Sense::Le, target - 1));
                        matches!(solve_ilp(nvars, &check, budget, stop), IlpStatus::Unsat)
                    } else {
                        false
                    }
                }
            }
            CardQuery::AtMost { n, .. } => {
                let target = u128::from(n);
                let lp_ub = lp_max_unit_sum(&tab, &vars, budget.max_pivots, stop);
                if let Some(Some(ub)) = lp_ub {
                    if ub <= target {
                        true
                    } else if ub <= target.saturating_add(1) {
                        let mut check = lin_cons.clone();
                        check.push(LinConstraint::unit_sum(&vars, Sense::Ge, target + 1));
                        matches!(solve_ilp(nvars, &check, budget, stop), IlpStatus::Unsat)
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            CardQuery::Exact { n, .. } => {
                let target = u128::from(n);
                let lb_ok = if n == 0 {
                    true
                } else {
                    lp_min_unit_sum(&tab, &vars, budget.max_pivots, stop)
                        .is_some_and(|lb| lb >= target)
                };
                let ub_ok = matches!(
                    lp_max_unit_sum(&tab, &vars, budget.max_pivots, stop),
                    Some(Some(ub)) if ub <= target
                );
                lb_ok && ub_ok
            }
        };
        if holds {
            entailed.push(qi);
        }
    }

    QcrOutcome::Sat { entailed }
}

/// Depth-first enumeration of valid concept truth masks over `0..na`, pruning branches
/// as soon as any subsumption, disjointness, or propositional clause is violated.
fn enumerate_concept_masks(
    na: usize,
    subs: &[(u32, u32)],
    disj: &[u64],
    clauses: &[(u64, u64)],
    max_masks: usize,
    stop: &dyn Fn() -> bool,
    out: &mut Vec<u64>,
) -> bool {
    // Stack frames: `(bit_index, assigned_mask, true_mask)`.
    let mut stack: Vec<(usize, u64, u64)> = vec![(0, 0, 0)];
    let mut steps = 0usize;

    while let Some((idx, assigned, trues)) = stack.pop() {
        steps += 1;
        if steps.is_multiple_of(256) && stop() {
            return false;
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
            out.push(trues);
            if out.len() > max_masks {
                return false;
            }
            continue;
        }

        let bit = 1u64 << idx;
        // Push false branch then true branch.
        stack.push((idx + 1, assigned | bit, trues));
        stack.push((idx + 1, assigned | bit, trues | bit));
    }
    true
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
    /// Mapping from local concept atom IDs back to interned `Ex` IDs (for named classes
    /// and interned expressions whose TBox subsumptions/disjointness/clauses can be projected).
    pub(crate) atom_to_ex: Vec<Option<Ex>>,
    /// Pre-interned pairwise filler existentials `(role, atom_a, atom_b, exist_ex)` so that
    /// when LP proves `min(role.(a ∧ b)) >= 1`, saturation emits `exist_ex` to verify
    /// satisfiability of the forced overlap `a ⊓ b`.
    pub(crate) overlap_exists: Vec<(Role, u32, u32, Ex)>,
    /// Pre-interned single-atom filler existentials `(role, atom, exist_ex)` so that
    /// when LP proves `min(role.atom) >= 1` (e.g. from `≥100 r.⊤` + `≤40 r.¬B`),
    /// saturation emits `exist_ex` to verify satisfiability of `atom`.
    pub(crate) single_exists: Vec<(Role, u32, Ex)>,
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
            .saturating_add(
                self.atom_to_ex
                    .capacity()
                    .saturating_mul(size_of::<Option<Ex>>()),
            )
            .saturating_add(
                self.overlap_exists
                    .capacity()
                    .saturating_mul(size_of::<(Role, u32, u32, Ex)>()),
            )
            .saturating_add(
                self.single_exists
                    .capacity()
                    .saturating_mul(size_of::<(Role, u32, Ex)>()),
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
                    size_of::<CardTarget>() + t.query.filler().bytes() + t.head.len() * size_of::<Ex>()
                })
                .sum::<usize>()
            + self.atom_to_ex.len() * size_of::<Option<Ex>>()
            + self.overlap_exists.len() * size_of::<(Role, u32, u32, Ex)>()
            + self.single_exists.len() * size_of::<(Role, u32, Ex)>()
    }
}

/// Immutable indexed algebraic cardinality engine attached to `DlIx`.
#[derive(Default)]
pub(crate) struct CardIx {
    pub(crate) premises: Vec<CardPremise>,
    pub(crate) by_holder: FxHashMap<Ex, Vec<u32>>,
    pub(crate) targets: Vec<CardTarget>,
    pub(crate) targets_by_role: FxHashMap<Role, Vec<u32>>,
    pub(crate) target_guards: FxHashSet<Ex>,
    pub(crate) overlap_exists: Vec<(Role, u32, u32, Ex)>,
    pub(crate) single_exists: Vec<(Role, u32, Ex)>,
    pub(crate) ex_to_atom: FxHashMap<Ex, u32>,
    pub(crate) bg: QcrBackground,
    /// Set of roles participating in at least one premise or target (for fast universal filtering).
    pub(crate) tracked_roles: FxHashSet<Role>,
}

impl CardIx {
    pub(crate) fn is_empty(&self) -> bool {
        self.premises.is_empty()
    }

    /// Builds `CardIx` from normalized `CardAx` plus closed role hierarchy, disjointness,
    /// ranges, and TBox subsumption/disjointness/clause background.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        card: &CardAx,
        role_supers: &[Vec<Role>],
        role_disjoint: &[(Role, Role)],
        role_ranges: &[Option<Ex>],
        told_subs: &[(Ex, Ex)],
        disjoint_sets: &[Vec<Ex>],
        dl_clauses: &[(Vec<Ex>, Vec<Ex>)],
        conj_operands: &[(Ex, Ex, Ex)],
    ) -> Self {
        if card.premises.is_empty() {
            return Self::default();
        }
        let mut by_holder: FxHashMap<Ex, Vec<u32>> = FxHashMap::default();
        let mut tracked_roles: FxHashSet<Role> = FxHashSet::default();
        for (i, p) in card.premises.iter().enumerate() {
            by_holder.entry(p.holder).or_default().push(i as u32);
            tracked_roles.insert(p.role);
        }
        let mut targets_by_role: FxHashMap<Role, Vec<u32>> = FxHashMap::default();
        let mut target_guards: FxHashSet<Ex> = FxHashSet::default();
        for (i, t) in card.targets.iter().enumerate() {
            targets_by_role.entry(t.query.role()).or_default().push(i as u32);
            tracked_roles.insert(t.query.role());
            if let Some(g) = t.guard {
                target_guards.insert(g);
            }
        }

        let mut ex_to_atom: FxHashMap<Ex, u32> = FxHashMap::default();
        for (aid, maybe_ex) in card.atom_to_ex.iter().enumerate() {
            if let Some(ex) = maybe_ex {
                ex_to_atom.insert(*ex, aid as u32);
            }
        }

        // Expand tracked roles with all superroles so role hierarchy & ranges match.
        let mut role_supers_map: FxHashMap<Role, Vec<Role>> = FxHashMap::default();
        for &r in &tracked_roles {
            let mut sups = role_supers
                .get(r as usize)
                .cloned()
                .unwrap_or_else(|| vec![r]);
            if sups.binary_search(&r).is_err() {
                sups.push(r);
                sups.sort_unstable();
            }
            role_supers_map.insert(r, sups);
        }
        // Include superroles in `tracked_roles` too for universal lookup.
        let extra_roles: Vec<Role> = role_supers_map
            .values()
            .flat_map(|v| v.iter().copied())
            .collect();
        for r in extra_roles {
            tracked_roles.insert(r);
            role_supers_map.entry(r).or_insert_with(|| {
                let mut sups = role_supers
                    .get(r as usize)
                    .cloned()
                    .unwrap_or_else(|| vec![r]);
                if sups.binary_search(&r).is_err() {
                    sups.push(r);
                    sups.sort_unstable();
                }
                sups
            });
        }

        let rdis: Vec<(Role, Role)> = role_disjoint
            .iter()
            .copied()
            .filter(|(a, b)| tracked_roles.contains(a) && tracked_roles.contains(b))
            .collect();

        // Compute transitive closure of told subsumptions (and conjunction projections)
        // starting from tracked `Ex` atoms and role ranges.
        let mut adj: FxHashMap<Ex, Vec<Ex>> = FxHashMap::default();
        for &(a, b) in told_subs {
            adj.entry(a).or_default().push(b);
        }
        for &(c, a, b) in conj_operands {
            let entry = adj.entry(c).or_default();
            entry.push(a);
            entry.push(b);
        }

        let bottom_ex = super::index::BOTTOM;
        // Project role ranges (expanding conjunctions and told superclasses) onto tracked atoms.
        let mut ranges: Vec<(Role, FillerExpr)> = Vec::new();
        for &r in &tracked_roles {
            if let Some(Some(ran)) = role_ranges.get(r as usize) {
                let mut seen: FxHashSet<Ex> = FxHashSet::default();
                let mut stack = vec![*ran];
                seen.insert(*ran);
                while let Some(u) = stack.pop() {
                    if u == bottom_ex {
                        ranges.push((r, FillerExpr::Bot));
                    } else if let Some(&aid) = ex_to_atom.get(&u) {
                        ranges.push((r, FillerExpr::Atom(aid)));
                    }
                    if let Some(nexts) = adj.get(&u) {
                        for &v in nexts {
                            if seen.insert(v) {
                                stack.push(v);
                            }
                        }
                    }
                }
            }
        }

        let mut atom_subs: Vec<(u32, u32)> = Vec::new();
        let mut atom_clauses: Vec<(Vec<u32>, Vec<u32>)> = Vec::new();
        for (&start_ex, &start_aid) in &ex_to_atom {
            let mut seen: FxHashSet<Ex> = FxHashSet::default();
            let mut stack = vec![start_ex];
            seen.insert(start_ex);
            while let Some(u) = stack.pop() {
                if u == bottom_ex {
                    atom_clauses.push((vec![start_aid], Vec::new()));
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
        }
        atom_subs.sort_unstable();
        atom_subs.dedup();

        // Project disjointness sets onto tracked atoms (also catching binary `a ⊓ b ⊑ ⊥`
        // via told subsumptions to BOTTOM).
        let mut atom_disjoint: Vec<Vec<u32>> = Vec::new();
        for set in disjoint_sets {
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
        // Check binary conjunctions `conj(a, b) ⊑ BOTTOM`.
        let mut bottom_reaching: FxHashSet<Ex> = FxHashSet::default();
        bottom_reaching.insert(bottom_ex);
        for &(a, b) in told_subs {
            if b == bottom_ex {
                bottom_reaching.insert(a);
            }
        }
        for &(c, a, b) in conj_operands {
            if bottom_reaching.contains(&c)
                && let (Some(&aa), Some(&ab)) = (ex_to_atom.get(&a), ex_to_atom.get(&b))
            {
                if aa != ab {
                    let mut pair = vec![aa, ab];
                    pair.sort_unstable();
                    atom_disjoint.push(pair);
                } else {
                    atom_clauses.push((vec![aa], Vec::new()));
                }
            }
        }
        atom_disjoint.sort_unstable();
        atom_disjoint.dedup();

        // Project propositional clauses over tracked atoms.
        for (body, head) in dl_clauses {
            let mut b_atoms = Vec::with_capacity(body.len());
            let mut h_atoms = Vec::with_capacity(head.len());
            let mut ok = true;
            for &b in body {
                if b == super::index::TOP {
                    continue;
                }
                if let Some(&aid) = ex_to_atom.get(&b) {
                    b_atoms.push(aid);
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            for &h in head {
                if h == bottom_ex {
                    continue;
                }
                if let Some(&aid) = ex_to_atom.get(&h) {
                    h_atoms.push(aid);
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                b_atoms.sort_unstable();
                b_atoms.dedup();
                h_atoms.sort_unstable();
                h_atoms.dedup();
                atom_clauses.push((b_atoms, h_atoms));
            }
        }
        atom_clauses.sort_unstable();
        atom_clauses.dedup();

        Self {
            premises: card.premises.clone(),
            by_holder,
            targets: card.targets.clone(),
            targets_by_role,
            target_guards,
            overlap_exists: card.overlap_exists.clone(),
            single_exists: card.single_exists.clone(),
            ex_to_atom,
            bg: QcrBackground {
                role_supers: role_supers_map,
                role_disjoint: rdis,
                role_ranges: ranges,
                atom_subs,
                atom_disjoint,
                atom_clauses,
                atom_caps: Vec::new(),
            },
            tracked_roles,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.premises
            .capacity()
            .saturating_mul(size_of::<CardPremise>())
            + self.premises.iter().map(|p| p.filler.bytes()).sum::<usize>()
            + self
                .targets
                .capacity()
                .saturating_mul(size_of::<CardTarget>())
            + self
                .targets
                .iter()
                .map(|t| t.query.filler().bytes() + t.head.capacity() * size_of::<Ex>())
                .sum::<usize>()
            + self
                .overlap_exists
                .capacity()
                .saturating_mul(size_of::<(Role, u32, u32, Ex)>())
            + self
                .single_exists
                .capacity()
                .saturating_mul(size_of::<(Role, u32, Ex)>())
    }

    pub(crate) fn logical_bytes(&self) -> usize {
        self.premises
            .iter()
            .map(|p| size_of::<CardPremise>() + p.filler.bytes())
            .sum::<usize>()
            + self
                .targets
                .iter()
                .map(|t| size_of::<CardTarget>() + t.query.filler().bytes() + t.head.len() * 4)
                .sum::<usize>()
            + self.overlap_exists.len() * size_of::<(Role, u32, u32, Ex)>()
            + self.single_exists.len() * size_of::<(Role, u32, Ex)>()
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
                entailed: vec![0, 2]
            }
        );

        // Tighten <= 60_000 to <= 59_999 => UNSAT!
        let mut unsat_cons = cons;
        unsat_cons[2].n = 59_999;
        let res2 = solve_qcr(&unsat_cons, &queries, &bg, SolveBudget::default(), &|| false);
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
            QcrOutcome::Sat { entailed: vec![0] }
        );
    }

    #[test]
    fn ilp_matches_brute_force_across_random_systems() {
        // Deterministic LCG over 500 small 3-variable systems with Le/Ge/Eq constraints.
        let mut seed: u64 = 0x5EED_CAFE_1234_5678;
        let mut next = || -> u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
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
}
