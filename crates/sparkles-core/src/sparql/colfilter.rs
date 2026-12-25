//! Homogeneous columnar filter kernels with exact scalar fallback.
//!
//! Common SPARQL `FILTER` predicates and join conditions compare inline-tagged columns
//! (`Tag::Int`, `Tag::Double`, `Tag::Bool`, `Tag::DateTime`, `Tag::Date`, or atomic
//! `Id` / `sameTerm` / `BOUND` predicates) against constants or other columns, combined
//! with `&&`, `||`, and `!`. When a chunk of rows is homogeneously typed and free of
//! edge cases (`UNDEF`, `NaN`, `-0.0`, mixed calendar timezones, or type promotions),
//! every leaf predicate is total (never raises a SPARQL type error), so three-valued
//! logic collapses to two-valued boolean operations over tight, auto-vectorizable loops.
//!
//! Mixed chunks use a bit mask per 64 rows. The kernels only inspect raw bits, so
//! even ill-typed operands are safe to evaluate speculatively. Scalar evaluation
//! replaces the entire expression result on exceptional rows before publication.
//!
//! Term ids also decide some comparisons of stored terms. Two terms of which one is an
//! IRI or a blank node are equal when their ids are, and the vocabulary keeps its IRIs
//! after its literals, so an id says whether its term is an IRI. A string is equal only
//! to itself, so a FILTER that keeps the rows equal to a constant string compares ids.
//! [`decided`] answers such conjuncts before any other conjunct reads a term.

use super::ctx::{Charge, Ctx};
use super::exec::PAR_THRESHOLD;
use super::expr::{CmpOp, Expr, Row, ebv};
use super::table::{Table, VarId};
use super::value::Value;
use crate::error::{Error, Result};
use crate::id::{Id, PAYLOAD_BITS, PAYLOAD_MASK, TAG_BITS, Tag};
use parking_lot::Mutex;
use rayon::prelude::*;
use std::sync::OnceLock;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

/// Rows processed per L1-resident chunk (also the cancellation polling cadence).
const CHUNK_LEN: usize = 1024;
/// Rows per parallel task when the table exceeds [`PAR_THRESHOLD`].
const PAR_CHUNK_LEN: usize = 4096;
/// Maximum expression nesting depth accepted by the columnar compiler.
const MAX_DEPTH: usize = 32;
/// Maximum compiled leaf atoms accepted by the columnar compiler so compilation and
/// range fusion stay strictly O(1) bounded in time and memory.
const MAX_ATOMS: usize = 64;
/// Maximum AST nodes visited while compiling a filter expression.
const MAX_NODES: usize = 128;
/// Maximum `IN` / `NOT IN` list length expanded into homogeneous disjunction/conjunction.
const MAX_IN_LIST: usize = 8;

const TAG_MASK: u64 = !PAYLOAD_MASK;
const DT_TZ_MASK: u64 = 0x7F;
const DT_TAG_TZ_MASK: u64 = TAG_MASK | DT_TZ_MASK;
const NEG_ZERO_BITS: u64 = (-0.0_f64).to_bits();
const ABS_BITS_MASK: u64 = 0x7FFF_FFFF_FFFF_FFFF;
const INF_BITS: u64 = 0x7FF0_0000_0000_0000;

#[cfg(test)]
#[derive(Default)]
struct ChunkCounters {
    fast: AtomicUsize,
    fallback: AtomicUsize,
    scalar_rows: AtomicUsize,
}

#[cfg(not(test))]
#[derive(Default)]
struct ChunkCounters;

impl ChunkCounters {
    #[inline(always)]
    fn inc_fast(&self) {
        #[cfg(test)]
        self.fast.fetch_add(1, AtomicOrdering::Relaxed);
    }

    #[inline(always)]
    fn inc_fallback(&self) {
        #[cfg(test)]
        self.fallback.fetch_add(1, AtomicOrdering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl RelOp {
    #[inline]
    fn from_cmp(op: CmpOp) -> Self {
        match op {
            CmpOp::Lt => Self::Lt,
            CmpOp::Le => Self::Le,
            CmpOp::Gt => Self::Gt,
            CmpOp::Ge => Self::Ge,
        }
    }

    #[inline]
    fn flip(self) -> Self {
        match self {
            Self::Eq => Self::Eq,
            Self::Ne => Self::Ne,
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Gt => Self::Lt,
            Self::Ge => Self::Le,
        }
    }

    #[inline]
    fn negate(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Ge => Self::Lt,
        }
    }
}

/// Homogeneity precondition required on a single column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColReq {
    /// Any valid SPARQL term (`tag >= 2`, i.e. not `Undef` and not `Special`).
    NonUndef,
    /// Inline `Tag::Int` (`xsd:integer`).
    Int,
    /// Inline `Tag::Bool` (`xsd:boolean`).
    Bool,
    /// A blank node, or a base-vocabulary IRI, whose raw id is at least `first_iri`.
    Atomic { first_iri: u64 },
    /// Inline `Tag::Double` (`xsd:double`) with no `NaN` and no `-0.0`.
    CleanDouble,
    /// Inline `Tag::DateTime` or `Tag::Date` with exact packed timezone bits `tz`.
    CalendarTz { tag: Tag, tz: u64 },
}

impl ColReq {
    /// Merge two requirements on the same column, returning `None` if they conflict.
    fn merge(self, other: Self) -> Option<Self> {
        if self == other {
            return Some(self);
        }
        match (self, other) {
            (Self::NonUndef, specific) | (specific, Self::NonUndef) => Some(specific),
            _ => None,
        }
    }

    #[inline]
    fn matches_id(self, id: Id) -> bool {
        match self {
            Self::NonUndef => (id.0 >> PAYLOAD_BITS) >= 2,
            Self::Int => (id.0 & TAG_MASK) == ((Tag::Int as u64) << PAYLOAD_BITS),
            Self::Bool => (id.0 & TAG_MASK) == ((Tag::Bool as u64) << PAYLOAD_BITS),
            Self::Atomic { first_iri } => {
                (id.0 & TAG_MASK) == ((Tag::BNode as u64) << PAYLOAD_BITS)
                    || (id.0 >= first_iri
                        && (id.0 & TAG_MASK) == ((Tag::Vocab as u64) << PAYLOAD_BITS))
            }
            Self::CleanDouble => is_clean_double(id),
            Self::CalendarTz { tag, tz } => {
                (id.0 & DT_TAG_TZ_MASK) == (((tag as u64) << PAYLOAD_BITS) | (tz & DT_TZ_MASK))
            }
        }
    }

    #[inline]
    fn matches_chunk(self, ids: &[Id]) -> bool {
        match self {
            Self::NonUndef => chunk_all_non_undef(ids),
            Self::Int => chunk_all_tag(ids, Tag::Int),
            Self::Bool => chunk_all_tag(ids, Tag::Bool),
            Self::Atomic { .. } => ids.iter().fold(true, |all, &id| all & self.matches_id(id)),
            Self::CleanDouble => chunk_all_clean_double(ids),
            Self::CalendarTz { tag, tz } => chunk_all_calendar_tz(ids, tag, tz),
        }
    }
}

/// Pairwise precondition for two calendar columns compared row by row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PairCalendarReq {
    left: usize,
    right: usize,
    tag: Tag,
}

impl PairCalendarReq {
    #[inline]
    fn matches_pair(self, a: Id, b: Id) -> bool {
        let expected = (self.tag as u64) << PAYLOAD_BITS;
        (((a.0 ^ expected) & TAG_MASK) | ((b.0 ^ expected) & TAG_MASK) | ((a.0 ^ b.0) & DT_TZ_MASK))
            == 0
    }

    #[inline]
    fn matches_chunk(self, left: &[Id], right: &[Id]) -> bool {
        chunk_all_calendar_pair_same_tz(left, right, self.tag)
    }
}

#[derive(Clone, Debug)]
enum Atom {
    BoolConst(bool),
    Bound {
        col: usize,
        negated: bool,
    },
    IntEbv {
        col: usize,
        negated: bool,
    },
    DoubleEbv {
        col: usize,
        negated: bool,
    },
    BoolEbv {
        col: usize,
        negated: bool,
    },
    IntCmpConst {
        col: usize,
        op: RelOp,
        rhs: i64,
    },
    /// Inclusive integer range `lo <= x && x <= hi` (with `lo <= hi`).
    IntRange {
        col: usize,
        lo: i64,
        hi: i64,
    },
    IntCmpCol {
        left: usize,
        right: usize,
        op: RelOp,
    },
    DoubleCmpConst {
        col: usize,
        op: RelOp,
        rhs: f64,
    },
    DoubleRange {
        col: usize,
        lo: f64,
        lo_inc: bool,
        hi: f64,
        hi_inc: bool,
    },
    DoubleCmpCol {
        left: usize,
        right: usize,
        op: RelOp,
    },
    BoolCmpConst {
        col: usize,
        op: RelOp,
        rhs: bool,
    },
    BoolCmpCol {
        left: usize,
        right: usize,
        op: RelOp,
    },
    CalendarCmpConst {
        col: usize,
        op: RelOp,
        rhs: u64,
    },
    /// Inclusive raw-Id range `lo <= id.0 && id.0 <= hi` for same-tag, same-tz calendars.
    CalendarRange {
        col: usize,
        lo: u64,
        hi: u64,
    },
    CalendarCmpCol {
        left: usize,
        right: usize,
        op: RelOp,
    },
    IdEqConst {
        col: usize,
        rhs: Id,
        negated: bool,
    },
    IdEqCol {
        left: usize,
        right: usize,
        negated: bool,
    },
}

#[derive(Clone, Debug)]
enum Plan {
    Atom(Atom),
    And(Vec<Plan>),
    Or(Vec<Plan>),
}

struct CompiledFilter {
    plan: Plan,
    col_reqs: Vec<(usize, ColReq)>,
    pair_reqs: Vec<PairCalendarReq>,
}

#[derive(Clone, Copy)]
enum ConstVal {
    Int(i64),
    Double(f64),
    Bool(bool),
    DateTime(Id),
    Date(Id),
    AtomicId(Id),
    /// An `xsd:string` literal.
    StringId(Id),
}

#[inline(always)]
fn is_neg_zero(f: f64) -> bool {
    f.to_bits() == NEG_ZERO_BITS
}

#[inline(always)]
fn is_clean_double_f64(f: f64) -> bool {
    !f.is_nan() && !is_neg_zero(f)
}

#[inline(always)]
fn is_clean_double(id: Id) -> bool {
    if (id.0 & TAG_MASK) != ((Tag::Double as u64) << PAYLOAD_BITS) {
        return false;
    }
    let bits = id.0 << TAG_BITS;
    bits != NEG_ZERO_BITS && (bits & ABS_BITS_MASK) <= INF_BITS
}

#[inline(always)]
fn decode_int(id: Id) -> i64 {
    ((id.0 << TAG_BITS) as i64) >> TAG_BITS
}

#[inline(always)]
fn decode_double(id: Id) -> f64 {
    f64::from_bits(id.0 << TAG_BITS)
}

#[inline(always)]
fn decode_bool(id: Id) -> bool {
    (id.0 & PAYLOAD_MASK) != 0
}

#[inline]
fn chunk_all_tag(ids: &[Id], tag: Tag) -> bool {
    let expected = (tag as u64) << PAYLOAD_BITS;
    let mut diff = 0u64;
    for &id in ids {
        diff |= (id.0 ^ expected) & TAG_MASK;
    }
    diff == 0
}

#[inline]
fn chunk_all_non_undef(ids: &[Id]) -> bool {
    let mut bad = false;
    for &id in ids {
        bad |= (id.0 >> PAYLOAD_BITS) < 2;
    }
    !bad
}

#[inline]
fn chunk_all_clean_double(ids: &[Id]) -> bool {
    let expected = (Tag::Double as u64) << PAYLOAD_BITS;
    let mut bad = false;
    for &id in ids {
        let tag_bad = (id.0 & TAG_MASK) != expected;
        let bits = id.0 << TAG_BITS;
        let val_bad = bits == NEG_ZERO_BITS || (bits & ABS_BITS_MASK) > INF_BITS;
        bad |= tag_bad | val_bad;
    }
    !bad
}

#[inline]
fn chunk_all_calendar_tz(ids: &[Id], tag: Tag, tz: u64) -> bool {
    let expected = ((tag as u64) << PAYLOAD_BITS) | (tz & DT_TZ_MASK);
    let mut diff = 0u64;
    for &id in ids {
        diff |= (id.0 ^ expected) & DT_TAG_TZ_MASK;
    }
    diff == 0
}

#[inline]
fn chunk_all_calendar_pair_same_tz(left: &[Id], right: &[Id], tag: Tag) -> bool {
    let expected = (tag as u64) << PAYLOAD_BITS;
    let mut diff = 0u64;
    for (&a, &b) in left.iter().zip(right) {
        diff |= ((a.0 ^ expected) & TAG_MASK)
            | ((b.0 ^ expected) & TAG_MASK)
            | ((a.0 ^ b.0) & DT_TZ_MASK);
    }
    diff == 0
}

struct Compiler<'a> {
    ctx: &'a Ctx,
    table: &'a Table,
    col_reqs: Vec<(usize, ColReq)>,
    pair_reqs: Vec<PairCalendarReq>,
    atoms: usize,
    nodes: usize,
}

impl<'a> Compiler<'a> {
    fn new(ctx: &'a Ctx, table: &'a Table) -> Self {
        Self {
            ctx,
            table,
            col_reqs: Vec::new(),
            pair_reqs: Vec::new(),
            atoms: 0,
            nodes: 0,
        }
    }

    fn tick_node(&mut self) -> Result<bool> {
        self.nodes += 1;
        if self.nodes.is_multiple_of(16) {
            self.ctx.check()?;
        }
        Ok(self.nodes <= MAX_NODES)
    }

    fn count_atom(&mut self) -> Option<()> {
        self.atoms += 1;
        (self.atoms <= MAX_ATOMS).then_some(())
    }

    fn require_col(&mut self, col: usize, req: ColReq) -> Option<()> {
        for p in &self.pair_reqs {
            if p.left == col || p.right == col {
                match req {
                    ColReq::NonUndef => {}
                    ColReq::CalendarTz { tag, .. } if tag == p.tag => {}
                    _ => return None,
                }
            }
        }
        if let Some((_, existing)) = self.col_reqs.iter_mut().find(|(c, _)| *c == col) {
            *existing = existing.merge(req)?;
            return Some(());
        }
        self.col_reqs.push((col, req));
        Some(())
    }

    fn require_pair_calendar(&mut self, left: usize, right: usize, tag: Tag) -> Option<()> {
        // Verify compatibility with any existing single-column requirements.
        for &(col, req) in &self.col_reqs {
            if col == left || col == right {
                match req {
                    ColReq::NonUndef => {}
                    ColReq::CalendarTz { tag: t, .. } if t == tag => {}
                    _ => return None,
                }
            }
        }
        let pair = PairCalendarReq { left, right, tag };
        if !self.pair_reqs.contains(&pair) {
            self.pair_reqs.push(pair);
        }
        Some(())
    }

    fn col_of(&self, v: VarId) -> Option<usize> {
        self.table.col_of(v)
    }

    /// Inspect a small sample of `col` to determine its dominant inline tag for
    /// column-vs-column or bare-variable predicates.
    fn sample_inline_tag(&self, col: usize) -> Option<Tag> {
        let slice = &self.table.cols[col];
        if slice.is_empty() {
            return None;
        }
        // Check first, middle, and last rows to handle leading UNDEF cleanly.
        for idx in [0, slice.len() / 2, slice.len() - 1] {
            let tag = slice[idx].tag();
            if matches!(
                tag,
                Tag::Int | Tag::Double | Tag::Bool | Tag::DateTime | Tag::Date | Tag::BNode
            ) {
                return Some(tag);
            }
        }
        None
    }

    /// The requirement of a column whose sampled bound values are all blank nodes or
    /// base-vocabulary IRIs.
    fn sample_atomic(&self, col: usize) -> Option<ColReq> {
        let vocab = &self.ctx.snap.generation.vocab;
        let first_iri = vocab
            .id_at(crate::vocab::VocabRank(vocab.first_iri()))
            .map_or(u64::MAX, |id| id.0);
        let req = ColReq::Atomic { first_iri };
        let slice = &self.table.cols[col];
        let last = slice.len().checked_sub(1)?;
        let mut bound = 0;
        for id in [slice[0], slice[last / 2], slice[last]] {
            if id.is_undef() {
                continue;
            }
            if !req.matches_id(id) {
                return None;
            }
            bound += 1;
        }
        (bound > 0).then_some(req)
    }

    fn extract_const(&self, e: &Expr, depth: usize) -> Option<ConstVal> {
        if depth > MAX_DEPTH {
            return None;
        }
        match e {
            Expr::Const(id) => {
                if (id.0 >> PAYLOAD_BITS) < 2 {
                    return None;
                }
                match id.tag() {
                    Tag::Int => Some(ConstVal::Int(decode_int(*id))),
                    Tag::Double => {
                        let d = decode_double(*id);
                        is_clean_double_f64(d).then_some(ConstVal::Double(d))
                    }
                    Tag::Bool => Some(ConstVal::Bool(decode_bool(*id))),
                    Tag::DateTime => Some(ConstVal::DateTime(*id)),
                    Tag::Date => Some(ConstVal::Date(*id)),
                    Tag::BNode => Some(ConstVal::AtomicId(*id)),
                    Tag::Vocab | Tag::Delta | Tag::Local => matches!(
                        self.ctx.kind(*id),
                        super::ctx::TermKind::Iri | super::ctx::TermKind::BNode
                    )
                    .then_some(ConstVal::AtomicId(*id)),
                    _ => None,
                }
            }
            Expr::Lit(_, val) => match val {
                Value::Integer(i) => Some(ConstVal::Int(i64::from(*i))),
                Value::Double(d) => {
                    let f = f64::from(*d);
                    is_clean_double_f64(f).then_some(ConstVal::Double(f))
                }
                Value::Bool(b) => Some(ConstVal::Bool(*b)),
                Value::Str(_) => self.extract_const_id(e).map(ConstVal::StringId),
                _ => None,
            },
            Expr::Neg(inner) => {
                if let Expr::Lit(_, Value::BigInteger(bi)) = inner.as_ref() {
                    return bi.negated().to_i64().map(ConstVal::Int);
                }
                match self.extract_const(inner, depth + 1)? {
                    ConstVal::Int(i) => i.checked_neg().map(ConstVal::Int),
                    ConstVal::Double(d) => {
                        let nd = -d;
                        is_clean_double_f64(nd).then_some(ConstVal::Double(nd))
                    }
                    _ => None,
                }
            }
            Expr::Pos(inner) => match self.extract_const(inner, depth + 1)? {
                c @ (ConstVal::Int(_) | ConstVal::Double(_)) => Some(c),
                _ => None,
            },
            _ => None,
        }
    }

    fn extract_const_id(&self, e: &Expr) -> Option<Id> {
        match e {
            Expr::Const(id) | Expr::Lit(id, _) if (id.0 >> PAYLOAD_BITS) >= 2 => Some(*id),
            _ => None,
        }
    }

    fn compile_expr(&mut self, e: &Expr, negated: bool, depth: usize) -> Result<Option<Plan>> {
        if depth > MAX_DEPTH || !self.tick_node()? {
            return Ok(None);
        }
        match e {
            Expr::Not(inner) => self.compile_expr(inner, !negated, depth + 1),
            Expr::And(a, b) => {
                if negated {
                    let Some(left) = self.compile_expr(a, true, depth + 1)? else {
                        return Ok(None);
                    };
                    let Some(right) = self.compile_expr(b, true, depth + 1)? else {
                        return Ok(None);
                    };
                    Ok(Some(merge_or(left, right)))
                } else {
                    let Some(left) = self.compile_expr(a, false, depth + 1)? else {
                        return Ok(None);
                    };
                    let Some(right) = self.compile_expr(b, false, depth + 1)? else {
                        return Ok(None);
                    };
                    Ok(Some(merge_and(left, right)))
                }
            }
            Expr::Or(a, b) => {
                if negated {
                    let Some(left) = self.compile_expr(a, true, depth + 1)? else {
                        return Ok(None);
                    };
                    let Some(right) = self.compile_expr(b, true, depth + 1)? else {
                        return Ok(None);
                    };
                    Ok(Some(merge_and(left, right)))
                } else {
                    let Some(left) = self.compile_expr(a, false, depth + 1)? else {
                        return Ok(None);
                    };
                    let Some(right) = self.compile_expr(b, false, depth + 1)? else {
                        return Ok(None);
                    };
                    Ok(Some(merge_or(left, right)))
                }
            }
            Expr::Bound(v) => {
                if self.count_atom().is_none() {
                    return Ok(None);
                }
                Ok(Some(match self.col_of(*v) {
                    Some(col) => Plan::Atom(Atom::Bound { col, negated }),
                    None => Plan::Atom(Atom::BoolConst(negated)),
                }))
            }
            Expr::Var(v) => {
                if self.count_atom().is_none() {
                    return Ok(None);
                }
                let Some(col) = self.col_of(*v) else {
                    return Ok(None);
                };
                let Some(tag) = self.sample_inline_tag(col) else {
                    return Ok(None);
                };
                Ok(match tag {
                    Tag::Bool => self
                        .require_col(col, ColReq::Bool)
                        .map(|()| Plan::Atom(Atom::BoolEbv { col, negated })),
                    Tag::Int => self
                        .require_col(col, ColReq::Int)
                        .map(|()| Plan::Atom(Atom::IntEbv { col, negated })),
                    Tag::Double => self
                        .require_col(col, ColReq::CleanDouble)
                        .map(|()| Plan::Atom(Atom::DoubleEbv { col, negated })),
                    _ => None,
                })
            }
            Expr::Const(_) | Expr::Lit(..) => {
                if self.count_atom().is_none() {
                    return Ok(None);
                }
                let Some(c) = self.extract_const(e, depth) else {
                    return Ok(None);
                };
                let b = match c {
                    ConstVal::Bool(b) => b,
                    ConstVal::Int(i) => i != 0,
                    ConstVal::Double(d) => d != 0.0,
                    _ => return Ok(None),
                };
                Ok(Some(Plan::Atom(Atom::BoolConst(if negated {
                    !b
                } else {
                    b
                }))))
            }
            Expr::Eq(a, b) => {
                let op = if negated { RelOp::Ne } else { RelOp::Eq };
                Ok(self.compile_rel(a, b, op, depth + 1))
            }
            Expr::Cmp(a, b, cmp) => {
                let mut op = RelOp::from_cmp(*cmp);
                if negated {
                    op = op.negate();
                }
                Ok(self.compile_rel(a, b, op, depth + 1))
            }
            Expr::SameTerm(a, b) => Ok(self.compile_same_term(a, b, negated)),
            Expr::In(lhs, list, _) => Ok(self.compile_in(lhs, list, negated, depth + 1)),
            _ => Ok(None),
        }
    }

    fn compile_same_term(&mut self, a: &Expr, b: &Expr, negated: bool) -> Option<Plan> {
        self.count_atom()?;
        match (a, b) {
            (Expr::Var(v), other) | (other, Expr::Var(v)) if !matches!(other, Expr::Var(_)) => {
                let col = self.col_of(*v)?;
                let rhs = self.extract_const_id(other)?;
                self.require_col(col, ColReq::NonUndef)?;
                Some(Plan::Atom(Atom::IdEqConst { col, rhs, negated }))
            }
            (Expr::Var(va), Expr::Var(vb)) => {
                let left = self.col_of(*va)?;
                let right = self.col_of(*vb)?;
                self.require_col(left, ColReq::NonUndef)?;
                self.require_col(right, ColReq::NonUndef)?;
                Some(Plan::Atom(Atom::IdEqCol {
                    left,
                    right,
                    negated,
                }))
            }
            _ => None,
        }
    }

    fn compile_in(
        &mut self,
        lhs: &Expr,
        list: &[Expr],
        negated: bool,
        depth: usize,
    ) -> Option<Plan> {
        let Expr::Var(v) = lhs else {
            return None;
        };
        let col = self.col_of(*v)?;
        if list.len() > MAX_IN_LIST {
            return None;
        }
        if list.is_empty() {
            self.count_atom()?;
            // `x IN ()` evaluates `x` first (errors on UNDEF), then returns false.
            self.require_col(col, ColReq::NonUndef)?;
            return Some(Plan::Atom(Atom::BoolConst(negated)));
        }
        if self.atoms.saturating_add(list.len()) > MAX_ATOMS {
            return None;
        }
        let op = if negated { RelOp::Ne } else { RelOp::Eq };
        let mut terms = Vec::with_capacity(list.len());
        for item in list {
            self.count_atom()?;
            let atom = self.compile_var_const_rel(col, item, op, depth)?;
            terms.push(Plan::Atom(atom));
        }
        if terms.len() == 1 {
            return terms.pop();
        }
        Some(if negated {
            Plan::And(terms)
        } else {
            Plan::Or(terms)
        })
    }

    fn compile_rel(&mut self, a: &Expr, b: &Expr, op: RelOp, depth: usize) -> Option<Plan> {
        self.count_atom()?;
        match (a, b) {
            (Expr::Var(va), Expr::Var(vb)) => {
                let left = self.col_of(*va)?;
                let right = self.col_of(*vb)?;
                let atom = self.compile_col_col_rel(left, right, op)?;
                Some(Plan::Atom(atom))
            }
            (Expr::Var(v), other) => {
                let col = self.col_of(*v)?;
                let atom = self.compile_var_const_rel(col, other, op, depth)?;
                Some(Plan::Atom(atom))
            }
            (other, Expr::Var(v)) => {
                let col = self.col_of(*v)?;
                let atom = self.compile_var_const_rel(col, other, op.flip(), depth)?;
                Some(Plan::Atom(atom))
            }
            _ => None,
        }
    }

    fn compile_var_const_rel(
        &mut self,
        col: usize,
        rhs_expr: &Expr,
        op: RelOp,
        depth: usize,
    ) -> Option<Atom> {
        let c = self.extract_const(rhs_expr, depth)?;
        match c {
            ConstVal::Int(rhs) => {
                self.require_col(col, ColReq::Int)?;
                Some(Atom::IntCmpConst { col, op, rhs })
            }
            ConstVal::Double(rhs) => {
                self.require_col(col, ColReq::CleanDouble)?;
                Some(Atom::DoubleCmpConst { col, op, rhs })
            }
            ConstVal::Bool(rhs) => {
                self.require_col(col, ColReq::Bool)?;
                Some(Atom::BoolCmpConst { col, op, rhs })
            }
            ConstVal::DateTime(id) => {
                self.require_col(
                    col,
                    ColReq::CalendarTz {
                        tag: Tag::DateTime,
                        tz: id.0 & DT_TZ_MASK,
                    },
                )?;
                Some(Atom::CalendarCmpConst { col, op, rhs: id.0 })
            }
            ConstVal::Date(id) => {
                self.require_col(
                    col,
                    ColReq::CalendarTz {
                        tag: Tag::Date,
                        tz: id.0 & DT_TZ_MASK,
                    },
                )?;
                Some(Atom::CalendarCmpConst { col, op, rhs: id.0 })
            }
            ConstVal::AtomicId(rhs) if matches!(op, RelOp::Eq | RelOp::Ne) => {
                self.require_col(col, ColReq::NonUndef)?;
                Some(Atom::IdEqConst {
                    col,
                    rhs,
                    negated: op == RelOp::Ne,
                })
            }
            // The filter keeps a row only when its value is this string, and no other
            // term has that value. A value whose comparison is an error drops the row as
            // an unequal one does, so no value needs a test. `!=` keeps a row unless the
            // comparison is an error, which only the datatype of the value tells.
            ConstVal::StringId(rhs) if op == RelOp::Eq => Some(Atom::IdEqConst {
                col,
                rhs,
                negated: false,
            }),
            ConstVal::AtomicId(_) | ConstVal::StringId(_) => None,
        }
    }

    fn compile_col_col_rel(&mut self, left: usize, right: usize, op: RelOp) -> Option<Atom> {
        let Some(tag) = self
            .sample_inline_tag(left)
            .filter(|tag| *tag != Tag::BNode)
        else {
            if !matches!(op, RelOp::Eq | RelOp::Ne) {
                return None;
            }
            // Terms are equal by their ids once either is an IRI or a blank node.
            let (left_req, right_req) = match self.sample_atomic(left) {
                Some(req) => (req, ColReq::NonUndef),
                None => (ColReq::NonUndef, self.sample_atomic(right)?),
            };
            self.require_col(left, left_req)?;
            self.require_col(right, right_req)?;
            return Some(Atom::IdEqCol {
                left,
                right,
                negated: op == RelOp::Ne,
            });
        };
        match tag {
            Tag::Int => {
                self.require_col(left, ColReq::Int)?;
                self.require_col(right, ColReq::Int)?;
                Some(Atom::IntCmpCol { left, right, op })
            }
            Tag::Double => {
                self.require_col(left, ColReq::CleanDouble)?;
                self.require_col(right, ColReq::CleanDouble)?;
                Some(Atom::DoubleCmpCol { left, right, op })
            }
            Tag::Bool => {
                self.require_col(left, ColReq::Bool)?;
                self.require_col(right, ColReq::Bool)?;
                Some(Atom::BoolCmpCol { left, right, op })
            }
            Tag::DateTime | Tag::Date => {
                self.require_pair_calendar(left, right, tag)?;
                Some(Atom::CalendarCmpCol { left, right, op })
            }
            _ => None,
        }
    }
}

fn merge_and(left: Plan, right: Plan) -> Plan {
    let mut terms = match left {
        Plan::And(v) => v,
        other => vec![other],
    };
    match right {
        Plan::And(v) => terms.extend(v),
        other => terms.push(other),
    }
    Plan::And(terms)
}

fn merge_or(left: Plan, right: Plan) -> Plan {
    let mut terms = match left {
        Plan::Or(v) => v,
        other => vec![other],
    };
    match right {
        Plan::Or(v) => terms.extend(v),
        other => terms.push(other),
    }
    Plan::Or(terms)
}

/// Fuse adjacent or sibling range bounds on the same column inside `Plan::And` into
/// single-pass `IntRange`, `DoubleRange`, or `CalendarRange` atoms.
fn optimize_plan(plan: Plan) -> Plan {
    match plan {
        Plan::Atom(a) => Plan::Atom(a),
        Plan::Or(terms) => Plan::Or(terms.into_iter().map(optimize_plan).collect()),
        Plan::And(terms) => {
            let terms: Vec<Plan> = terms.into_iter().map(optimize_plan).collect();
            let fused = fuse_and_ranges(terms);
            if fused.len() == 1 {
                fused.into_iter().next().unwrap()
            } else {
                Plan::And(fused)
            }
        }
    }
}

fn fuse_and_ranges(terms: Vec<Plan>) -> Vec<Plan> {
    let mut out: Vec<Plan> = Vec::with_capacity(terms.len());
    for term in terms {
        if let Plan::Atom(atom) = &term {
            let mut merged = false;
            for prev in &mut out {
                if let Plan::Atom(prev_atom) = prev
                    && let Some(combined) = try_fuse_pair(prev_atom, atom)
                {
                    *prev_atom = combined;
                    merged = true;
                    break;
                }
            }
            if merged {
                continue;
            }
        }
        out.push(term);
    }
    out
}

fn int_bound_to_range(op: RelOp, rhs: i64) -> Option<(i64, i64)> {
    match op {
        RelOp::Ge => Some((rhs, i64::MAX)),
        RelOp::Gt => Some((rhs.checked_add(1)?, i64::MAX)),
        RelOp::Le => Some((i64::MIN, rhs)),
        RelOp::Lt => Some((i64::MIN, rhs.checked_sub(1)?)),
        _ => None,
    }
}

fn cal_bound_to_range(op: RelOp, rhs: u64) -> Option<(u64, u64)> {
    match op {
        RelOp::Ge => Some((rhs, u64::MAX)),
        RelOp::Gt => Some((rhs.checked_add(1)?, u64::MAX)),
        RelOp::Le => Some((0, rhs)),
        RelOp::Lt => Some((0, rhs.checked_sub(1)?)),
        _ => None,
    }
}

fn try_fuse_pair(a: &Atom, b: &Atom) -> Option<Atom> {
    match (a, b) {
        (
            &Atom::IntCmpConst {
                col: c1,
                op: op1,
                rhs: r1,
            },
            &Atom::IntCmpConst {
                col: c2,
                op: op2,
                rhs: r2,
            },
        ) if c1 == c2 => {
            let (lo1, hi1) = int_bound_to_range(op1, r1)?;
            let (lo2, hi2) = int_bound_to_range(op2, r2)?;
            let lo = lo1.max(lo2);
            let hi = hi1.min(hi2);
            if lo > hi {
                Some(Atom::BoolConst(false))
            } else {
                Some(Atom::IntRange { col: c1, lo, hi })
            }
        }
        (
            &Atom::IntRange {
                col: c1,
                lo: lo1,
                hi: hi1,
            },
            &Atom::IntCmpConst {
                col: c2,
                op: op2,
                rhs: r2,
            },
        ) if c1 == c2 => {
            let (lo2, hi2) = int_bound_to_range(op2, r2)?;
            let lo = lo1.max(lo2);
            let hi = hi1.min(hi2);
            if lo > hi {
                Some(Atom::BoolConst(false))
            } else {
                Some(Atom::IntRange { col: c1, lo, hi })
            }
        }
        (
            &Atom::DoubleCmpConst {
                col: c1,
                op: op1,
                rhs: r1,
            },
            &Atom::DoubleCmpConst {
                col: c2,
                op: op2,
                rhs: r2,
            },
        ) if c1 == c2 => match (op1, op2) {
            (RelOp::Gt | RelOp::Ge, RelOp::Lt | RelOp::Le) => Some(Atom::DoubleRange {
                col: c1,
                lo: r1,
                lo_inc: op1 == RelOp::Ge,
                hi: r2,
                hi_inc: op2 == RelOp::Le,
            }),
            (RelOp::Lt | RelOp::Le, RelOp::Gt | RelOp::Ge) => Some(Atom::DoubleRange {
                col: c1,
                lo: r2,
                lo_inc: op2 == RelOp::Ge,
                hi: r1,
                hi_inc: op1 == RelOp::Le,
            }),
            _ => None,
        },
        (
            &Atom::CalendarCmpConst {
                col: c1,
                op: op1,
                rhs: r1,
            },
            &Atom::CalendarCmpConst {
                col: c2,
                op: op2,
                rhs: r2,
            },
        ) if c1 == c2 => {
            let (lo1, hi1) = cal_bound_to_range(op1, r1)?;
            let (lo2, hi2) = cal_bound_to_range(op2, r2)?;
            let lo = lo1.max(lo2);
            let hi = hi1.min(hi2);
            if lo > hi {
                Some(Atom::BoolConst(false))
            } else {
                Some(Atom::CalendarRange { col: c1, lo, hi })
            }
        }
        (
            &Atom::CalendarRange {
                col: c1,
                lo: lo1,
                hi: hi1,
            },
            &Atom::CalendarCmpConst {
                col: c2,
                op: op2,
                rhs: r2,
            },
        ) if c1 == c2 => {
            let (lo2, hi2) = cal_bound_to_range(op2, r2)?;
            let lo = lo1.max(lo2);
            let hi = hi1.min(hi2);
            if lo > hi {
                Some(Atom::BoolConst(false))
            } else {
                Some(Atom::CalendarRange { col: c1, lo, hi })
            }
        }
        _ => None,
    }
}

fn compile(ctx: &Ctx, table: &Table, exprs: &[Expr]) -> Result<Option<CompiledFilter>> {
    ctx.check()?;
    if exprs.is_empty() || exprs.len() > MAX_ATOMS {
        return Ok(None);
    }
    let mut compiler = Compiler::new(ctx, table);
    let mut root: Option<Plan> = None;
    for e in exprs {
        let Some(p) = compiler.compile_expr(e, false, 0)? else {
            return Ok(None);
        };
        root = Some(match root {
            None => p,
            Some(prev) => merge_and(prev, p),
        });
    }
    ctx.check()?;
    let Some(root) = root else {
        return Ok(None);
    };
    let plan = optimize_plan(root);
    Ok(Some(CompiledFilter {
        plan,
        col_reqs: compiler.col_reqs,
        pair_reqs: compiler.pair_reqs,
    }))
}

impl CompiledFilter {
    /// Quick O(1) probe on up to 16 evenly-spaced rows so predominantly non-matching
    /// (e.g. vocabulary string) tables bail out immediately without entering the kernel.
    fn probe_matches(&self, t: &Table) -> bool {
        let n = t.len();
        let (hits, samples) = self.probe(t);
        if samples == 0 {
            return true;
        }
        // For large tables (> PAR_THRESHOLD), require strong homogeneity (>= 75%) so
        // heavily mixed vocabulary/inline tables keep `decode_for` in `filter_mask`.
        if n > PAR_THRESHOLD {
            hits * 4 >= samples * 3
        } else {
            hits > 0
        }
    }

    /// How many of the evenly-spaced sample rows meet the preconditions, and how many
    /// were sampled: none of an empty table or without preconditions.
    fn probe(&self, t: &Table) -> (usize, usize) {
        let n = t.len();
        if n == 0 || (self.col_reqs.is_empty() && self.pair_reqs.is_empty()) {
            return (0, 0);
        }
        let samples = n.min(16);
        let mut hits = 0usize;
        for s in 0..samples {
            let row = if samples == n {
                s
            } else {
                (s * (n - 1)) / (samples - 1)
            };
            let ok = self.row_matches(&t.cols, row);
            if ok {
                hits += 1;
            }
        }
        (hits, samples)
    }

    #[inline]
    fn row_matches(&self, cols: &[Vec<Id>], row: usize) -> bool {
        self.col_reqs
            .iter()
            .all(|&(c, req)| req.matches_id(cols[c][row]))
            && self
                .pair_reqs
                .iter()
                .all(|p| p.matches_pair(cols[p.left][row], cols[p.right][row]))
    }

    #[inline]
    fn chunk_is_homogeneous(&self, cols: &[Vec<Id>], start: usize, end: usize) -> bool {
        for &(c, req) in &self.col_reqs {
            if !req.matches_chunk(&cols[c][start..end]) {
                return false;
            }
        }
        for &p in &self.pair_reqs {
            if !p.matches_chunk(&cols[p.left][start..end], &cols[p.right][start..end]) {
                return false;
            }
        }
        true
    }
}

trait MaskCombine {
    fn apply(dst: &mut bool, val: bool);
}

struct Set;
impl MaskCombine for Set {
    #[inline(always)]
    fn apply(dst: &mut bool, val: bool) {
        *dst = val;
    }
}

struct BitAnd;
impl MaskCombine for BitAnd {
    #[inline(always)]
    fn apply(dst: &mut bool, val: bool) {
        *dst &= val;
    }
}

struct BitOr;
impl MaskCombine for BitOr {
    #[inline(always)]
    fn apply(dst: &mut bool, val: bool) {
        *dst |= val;
    }
}

macro_rules! cmp_const_loop {
    ($out:expr, $slice:expr, $decode:expr, $op:expr, $rhs:expr, $C:ty) => {{
        match $op {
            RelOp::Eq => {
                for (dst, &id) in $out.iter_mut().zip($slice) {
                    <$C>::apply(dst, $decode(id) == $rhs);
                }
            }
            RelOp::Ne => {
                for (dst, &id) in $out.iter_mut().zip($slice) {
                    <$C>::apply(dst, $decode(id) != $rhs);
                }
            }
            RelOp::Lt => {
                for (dst, &id) in $out.iter_mut().zip($slice) {
                    <$C>::apply(dst, $decode(id) < $rhs);
                }
            }
            RelOp::Le => {
                for (dst, &id) in $out.iter_mut().zip($slice) {
                    <$C>::apply(dst, $decode(id) <= $rhs);
                }
            }
            RelOp::Gt => {
                for (dst, &id) in $out.iter_mut().zip($slice) {
                    <$C>::apply(dst, $decode(id) > $rhs);
                }
            }
            RelOp::Ge => {
                for (dst, &id) in $out.iter_mut().zip($slice) {
                    <$C>::apply(dst, $decode(id) >= $rhs);
                }
            }
        }
    }};
}

macro_rules! cmp_col_loop {
    ($out:expr, $left:expr, $right:expr, $decode:expr, $op:expr, $C:ty) => {{
        match $op {
            RelOp::Eq => {
                for ((dst, &a), &b) in $out.iter_mut().zip($left).zip($right) {
                    <$C>::apply(dst, $decode(a) == $decode(b));
                }
            }
            RelOp::Ne => {
                for ((dst, &a), &b) in $out.iter_mut().zip($left).zip($right) {
                    <$C>::apply(dst, $decode(a) != $decode(b));
                }
            }
            RelOp::Lt => {
                for ((dst, &a), &b) in $out.iter_mut().zip($left).zip($right) {
                    <$C>::apply(dst, $decode(a) < $decode(b));
                }
            }
            RelOp::Le => {
                for ((dst, &a), &b) in $out.iter_mut().zip($left).zip($right) {
                    <$C>::apply(dst, $decode(a) <= $decode(b));
                }
            }
            RelOp::Gt => {
                for ((dst, &a), &b) in $out.iter_mut().zip($left).zip($right) {
                    <$C>::apply(dst, $decode(a) > $decode(b));
                }
            }
            RelOp::Ge => {
                for ((dst, &a), &b) in $out.iter_mut().zip($left).zip($right) {
                    <$C>::apply(dst, $decode(a) >= $decode(b));
                }
            }
        }
    }};
}

#[inline(always)]
fn raw_u64(id: Id) -> u64 {
    id.0
}

fn eval_atom<C: MaskCombine>(atom: &Atom, cols: &[Vec<Id>], start: usize, out: &mut [bool]) {
    let end = start + out.len();
    match *atom {
        Atom::BoolConst(val) => {
            for dst in out.iter_mut() {
                C::apply(dst, val);
            }
        }
        Atom::Bound { col, negated } => {
            let slice = &cols[col][start..end];
            if negated {
                for (dst, &id) in out.iter_mut().zip(slice) {
                    C::apply(dst, id.0 == 0);
                }
            } else {
                for (dst, &id) in out.iter_mut().zip(slice) {
                    C::apply(dst, id.0 != 0);
                }
            }
        }
        Atom::IntEbv { col, negated }
        | Atom::DoubleEbv { col, negated }
        | Atom::BoolEbv { col, negated } => {
            // For Tag::Int, CleanDouble (no NaN, no -0.0), and Tag::Bool, payload == 0 iff
            // the value has effective boolean value `false`.
            let slice = &cols[col][start..end];
            if negated {
                for (dst, &id) in out.iter_mut().zip(slice) {
                    C::apply(dst, (id.0 & PAYLOAD_MASK) == 0);
                }
            } else {
                for (dst, &id) in out.iter_mut().zip(slice) {
                    C::apply(dst, (id.0 & PAYLOAD_MASK) != 0);
                }
            }
        }
        Atom::IntCmpConst { col, op, rhs } => {
            let slice = &cols[col][start..end];
            if matches!(op, RelOp::Eq | RelOp::Ne)
                && let Some(rhs_id) = Id::from_i64(rhs)
            {
                let raw = rhs_id.0;
                if op == RelOp::Eq {
                    for (dst, &id) in out.iter_mut().zip(slice) {
                        C::apply(dst, id.0 == raw);
                    }
                } else {
                    for (dst, &id) in out.iter_mut().zip(slice) {
                        C::apply(dst, id.0 != raw);
                    }
                }
                return;
            }
            cmp_const_loop!(out, slice, decode_int, op, rhs, C);
        }
        Atom::IntRange { col, lo, hi } => {
            let slice = &cols[col][start..end];
            let span = hi.wrapping_sub(lo) as u64;
            for (dst, &id) in out.iter_mut().zip(slice) {
                let v = decode_int(id);
                C::apply(dst, (v.wrapping_sub(lo) as u64) <= span);
            }
        }
        Atom::IntCmpCol { left, right, op } => {
            let l = &cols[left][start..end];
            let r = &cols[right][start..end];
            if matches!(op, RelOp::Eq | RelOp::Ne) {
                if op == RelOp::Eq {
                    for ((dst, &a), &b) in out.iter_mut().zip(l).zip(r) {
                        C::apply(dst, a.0 == b.0);
                    }
                } else {
                    for ((dst, &a), &b) in out.iter_mut().zip(l).zip(r) {
                        C::apply(dst, a.0 != b.0);
                    }
                }
                return;
            }
            cmp_col_loop!(out, l, r, decode_int, op, C);
        }
        Atom::DoubleCmpConst { col, op, rhs } => {
            let slice = &cols[col][start..end];
            cmp_const_loop!(out, slice, decode_double, op, rhs, C);
        }
        Atom::DoubleRange {
            col,
            lo,
            lo_inc,
            hi,
            hi_inc,
        } => {
            let slice = &cols[col][start..end];
            match (lo_inc, hi_inc) {
                (true, true) => {
                    for (dst, &id) in out.iter_mut().zip(slice) {
                        let v = decode_double(id);
                        C::apply(dst, v >= lo && v <= hi);
                    }
                }
                (true, false) => {
                    for (dst, &id) in out.iter_mut().zip(slice) {
                        let v = decode_double(id);
                        C::apply(dst, v >= lo && v < hi);
                    }
                }
                (false, true) => {
                    for (dst, &id) in out.iter_mut().zip(slice) {
                        let v = decode_double(id);
                        C::apply(dst, v > lo && v <= hi);
                    }
                }
                (false, false) => {
                    for (dst, &id) in out.iter_mut().zip(slice) {
                        let v = decode_double(id);
                        C::apply(dst, v > lo && v < hi);
                    }
                }
            }
        }
        Atom::DoubleCmpCol { left, right, op } => {
            let l = &cols[left][start..end];
            let r = &cols[right][start..end];
            cmp_col_loop!(out, l, r, decode_double, op, C);
        }
        Atom::BoolCmpConst { col, op, rhs } => {
            let slice = &cols[col][start..end];
            cmp_const_loop!(out, slice, decode_bool, op, rhs, C);
        }
        Atom::BoolCmpCol { left, right, op } => {
            let l = &cols[left][start..end];
            let r = &cols[right][start..end];
            cmp_col_loop!(out, l, r, decode_bool, op, C);
        }
        Atom::CalendarCmpConst { col, op, rhs } => {
            let slice = &cols[col][start..end];
            cmp_const_loop!(out, slice, raw_u64, op, rhs, C);
        }
        Atom::CalendarRange { col, lo, hi } => {
            let slice = &cols[col][start..end];
            let span = hi - lo;
            for (dst, &id) in out.iter_mut().zip(slice) {
                C::apply(dst, id.0.wrapping_sub(lo) <= span);
            }
        }
        Atom::CalendarCmpCol { left, right, op } => {
            let l = &cols[left][start..end];
            let r = &cols[right][start..end];
            cmp_col_loop!(out, l, r, raw_u64, op, C);
        }
        Atom::IdEqConst { col, rhs, negated } => {
            let slice = &cols[col][start..end];
            let raw = rhs.0;
            if negated {
                for (dst, &id) in out.iter_mut().zip(slice) {
                    C::apply(dst, id.0 != raw);
                }
            } else {
                for (dst, &id) in out.iter_mut().zip(slice) {
                    C::apply(dst, id.0 == raw);
                }
            }
        }
        Atom::IdEqCol {
            left,
            right,
            negated,
        } => {
            let l = &cols[left][start..end];
            let r = &cols[right][start..end];
            if negated {
                for ((dst, &a), &b) in out.iter_mut().zip(l).zip(r) {
                    C::apply(dst, a.0 != b.0);
                }
            } else {
                for ((dst, &a), &b) in out.iter_mut().zip(l).zip(r) {
                    C::apply(dst, a.0 == b.0);
                }
            }
        }
    }
}

#[inline]
fn all_false(mask: &[bool]) -> bool {
    !mask.iter().any(|&b| b)
}

#[inline]
fn all_true(mask: &[bool]) -> bool {
    mask.iter().all(|&b| b)
}

fn eval_plan_set(plan: &Plan, cols: &[Vec<Id>], start: usize, out: &mut [bool]) {
    match plan {
        Plan::Atom(atom) => eval_atom::<Set>(atom, cols, start, out),
        Plan::And(terms) => {
            let Some((first, rest)) = terms.split_first() else {
                out.fill(true);
                return;
            };
            eval_plan_set(first, cols, start, out);
            for term in rest {
                if all_false(out) {
                    break;
                }
                eval_plan_and(term, cols, start, out);
            }
        }
        Plan::Or(terms) => {
            let Some((first, rest)) = terms.split_first() else {
                out.fill(false);
                return;
            };
            eval_plan_set(first, cols, start, out);
            for term in rest {
                if all_true(out) {
                    break;
                }
                eval_plan_or(term, cols, start, out);
            }
        }
    }
}

fn eval_plan_and(plan: &Plan, cols: &[Vec<Id>], start: usize, out: &mut [bool]) {
    match plan {
        Plan::Atom(atom) => eval_atom::<BitAnd>(atom, cols, start, out),
        Plan::And(terms) => {
            for term in terms {
                if all_false(out) {
                    break;
                }
                eval_plan_and(term, cols, start, out);
            }
        }
        Plan::Or(_) => {
            if all_false(out) {
                return;
            }
            let mut tmp = [false; CHUNK_LEN];
            let sub = &mut tmp[..out.len()];
            eval_plan_set(plan, cols, start, sub);
            for (dst, &src) in out.iter_mut().zip(sub.iter()) {
                *dst &= src;
            }
        }
    }
}

fn eval_plan_or(plan: &Plan, cols: &[Vec<Id>], start: usize, out: &mut [bool]) {
    match plan {
        Plan::Atom(atom) => eval_atom::<BitOr>(atom, cols, start, out),
        Plan::Or(terms) => {
            for term in terms {
                if all_true(out) {
                    break;
                }
                eval_plan_or(term, cols, start, out);
            }
        }
        Plan::And(_) => {
            if all_true(out) {
                return;
            }
            let mut tmp = [false; CHUNK_LEN];
            let sub = &mut tmp[..out.len()];
            eval_plan_set(plan, cols, start, sub);
            for (dst, &src) in out.iter_mut().zip(sub.iter()) {
                *dst |= src;
            }
        }
    }
}

/// Lazily initialized, budget-charged `var_map` shared across scalar fallback chunks.
/// `cell` is declared before `charge` so the map is freed before its budget credit drops.
struct FallbackMap<'c> {
    cell: OnceLock<Vec<Option<usize>>>,
    charge: Mutex<Option<Charge<'c>>>,
}

impl<'c> FallbackMap<'c> {
    fn new() -> Self {
        Self {
            cell: OnceLock::new(),
            charge: Mutex::new(None),
        }
    }

    fn get(&self, ctx: &'c Ctx, t: &Table) -> Result<&[Option<usize>]> {
        if let Some(map) = self.cell.get() {
            return Ok(map.as_slice());
        }
        let mut guard = self.charge.lock();
        if let Some(map) = self.cell.get() {
            return Ok(map.as_slice());
        }
        let (charge, map) = t.charged_var_map(ctx)?;
        *guard = Some(charge);
        let _ = self.cell.set(map);
        Ok(self.cell.get().expect("initialized").as_slice())
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_chunk<'c>(
    compiled: &CompiledFilter,
    ctx: &'c Ctx,
    t: &Table,
    exprs: &[Expr],
    fallback: &FallbackMap<'c>,
    counters: &ChunkCounters,
    start: usize,
    out: &mut [bool],
) -> Result<()> {
    ctx.check()?;
    let exceptions = compiled.mask(&t.cols, start, out);
    if exceptions.iter().all(|&bits| bits == 0) {
        counters.inc_fast();
        return Ok(());
    }
    counters.inc_fallback();
    let var_map = fallback.get(ctx, t)?;
    for (word, mut bits) in exceptions.into_iter().enumerate() {
        if bits != 0 {
            ctx.check()?;
        }
        while bits != 0 {
            let offset = word * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            #[cfg(test)]
            counters.scalar_rows.fetch_add(1, AtomicOrdering::Relaxed);
            let row = Row {
                table: t,
                i: start + offset,
                map: var_map,
                dec: None,
                exists: None,
            };
            out[offset] = exprs.iter().all(|e| ebv(e, &row, ctx).unwrap_or(false));
        }
    }
    ctx.check()
}

impl CompiledFilter {
    fn mask(&self, cols: &[Vec<Id>], start: usize, out: &mut [bool]) -> [u64; CHUNK_LEN / 64] {
        debug_assert!(out.len() <= CHUNK_LEN);
        let mut exceptions = [0; CHUNK_LEN / 64];
        if !self.chunk_is_homogeneous(cols, start, start + out.len()) {
            for offset in 0..out.len() {
                if !self.row_matches(cols, start + offset) {
                    exceptions[offset / 64] |= 1 << (offset % 64);
                }
            }
        }
        eval_plan_set(&self.plan, cols, start, out);
        exceptions
    }
}

/// Most conjuncts of one filter that [`decided`] tries.
const MAX_DECIDED: usize = 16;

/// What [`decided`] made of a filter, with the memory that holds it.
pub(super) struct Decided<'c> {
    /// The rows that pass every conjunct that the ids decide.
    pub(super) keep: Vec<bool>,
    /// The other conjuncts, in their order.
    pub(super) rest: Vec<Expr>,
    /// Covers `keep`.
    pub(super) mask_charge: Charge<'c>,
    /// Covers `rest`, and is held until those conjuncts have run.
    pub(super) rest_charge: Charge<'c>,
}

/// The conjuncts of `exprs` that the raw ids of `t` decide on every row: the mask of the
/// rows that pass them all, and the other conjuncts, which then read the terms of those
/// rows only. `None` when there is no such conjunct, the table is small, or evaluating a
/// conjunct for fewer rows could be observed. A conjunct with one exceptional row is left
/// whole to the general filter, which reads each distinct term once. The masks and the
/// copies of the other conjuncts are optional memory, and a budget without room for them
/// leaves the filter as it was.
pub(super) fn decided<'c>(ctx: &'c Ctx, t: &Table, exprs: &[Expr]) -> Result<Option<Decided<'c>>> {
    // An application callback, `se:cacheRm()` or another observable call in a conjunct
    // must run in the conjunction's order, on the rows the generic filter gives it (spec
    // P03 section 4).
    if !ctx.opt.expr_cache
        || ctx.calls_extensions
        || t.len() < super::exprcache::MIN_ROWS
        || exprs
            .iter()
            .any(|e| super::exprcache::observable(ctx, e).is_some())
    {
        return Ok(None);
    }
    // The conjuncts in their order, from a stack that a long chain does not outgrow.
    let mut conj = Vec::new();
    let mut stack: Vec<&Expr> = exprs.iter().rev().take(MAX_DECIDED + 1).collect();
    while let Some(e) = stack.pop() {
        if conj.len() + stack.len() >= MAX_DECIDED {
            return Ok(None);
        }
        match e {
            Expr::And(a, b) => stack.extend([&**b, &**a]),
            _ => conj.push(e),
        }
    }
    let Some(mask_charge) = ctx.try_charge_optional(t.len() as u64 * 2) else {
        return Ok(None);
    };
    let mut keep: Option<Vec<bool>> = None;
    let mut rest: Vec<&Expr> = Vec::new();
    let mut mask = Vec::new();
    for e in conj {
        if !exact_mask(ctx, t, e, &mut mask)? {
            rest.push(e);
            continue;
        }
        match &mut keep {
            None => keep = Some(std::mem::take(&mut mask)),
            Some(keep) => keep.iter_mut().zip(&mask).for_each(|(k, m)| *k &= *m),
        }
    }
    let Some(keep) = keep else {
        return Ok(None);
    };
    let copies = super::checked_layout::expressions_owned_bytes(rest.iter().copied())
        .saturating_add((rest.len() * size_of::<Expr>()) as u64);
    let Some(rest_charge) = ctx.try_charge_optional(copies) else {
        return Ok(None);
    };
    Ok(Some(Decided {
        keep,
        rest: rest.into_iter().cloned().collect(),
        mask_charge,
        rest_charge,
    }))
}

/// Evaluate `e` into `mask` when every row of `t` meets its preconditions, and say
/// whether it was. The first chunk with an exceptional row ends the attempt.
fn exact_mask(ctx: &Ctx, t: &Table, e: &Expr, mask: &mut Vec<bool>) -> Result<bool> {
    let Some(compiled) = compile(ctx, t, std::slice::from_ref(e))? else {
        return Ok(false);
    };
    let (hits, samples) = compiled.probe(t);
    if hits < samples {
        return Ok(false);
    }
    mask.clear();
    mask.resize(t.len(), false);
    let chunk = |start: usize, out: &mut [bool]| -> std::result::Result<(), Option<Error>> {
        ctx.check().map_err(Some)?;
        if !compiled.chunk_is_homogeneous(&t.cols, start, start + out.len()) {
            return Err(None);
        }
        eval_plan_set(&compiled.plan, &t.cols, start, out);
        Ok(())
    };
    let piece = |start: usize, out: &mut [bool]| {
        out.chunks_mut(CHUNK_LEN)
            .enumerate()
            .try_for_each(|(i, out)| chunk(start + i * CHUNK_LEN, out))
    };
    let done = if t.len() > PAR_THRESHOLD {
        mask.par_chunks_mut(PAR_CHUNK_LEN)
            .enumerate()
            .try_for_each(|(i, out)| piece(i * PAR_CHUNK_LEN, out))
    } else {
        piece(0, mask)
    };
    match done {
        Ok(()) => Ok(true),
        Err(None) => Ok(false),
        Err(Some(error)) => Err(error),
    }
}

/// Try to evaluate `exprs` over `t` using homogeneous columnar filter kernels, falling
/// back to exact scalar evaluation on exceptional rows. Returns `Ok(None)` when
/// `exprs` cannot be compiled or the table does not appear to match the inline tags.
pub(super) fn try_filter_mask(ctx: &Ctx, t: &Table, exprs: &[Expr]) -> Result<Option<Vec<bool>>> {
    #[allow(clippy::default_constructed_unit_structs)]
    let counters = ChunkCounters::default();
    try_filter_mask_counted(ctx, t, exprs, &counters)
}

fn try_filter_mask_counted(
    ctx: &Ctx,
    t: &Table,
    exprs: &[Expr],
    counters: &ChunkCounters,
) -> Result<Option<Vec<bool>>> {
    if !ctx.opt.expr_cache {
        return Ok(None);
    }
    ctx.check()?;
    if t.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let Some(compiled) = compile(ctx, t, exprs)? else {
        return Ok(None);
    };
    if !compiled.probe_matches(t) {
        return Ok(None);
    }
    ctx.check()?;
    let n = t.len();
    let mut keep = vec![false; n];
    let fallback = FallbackMap::new();
    let par_charge = if n > PAR_THRESHOLD && rayon::current_num_threads() > 1 {
        ctx.charge((rayon::current_num_threads() as u64).saturating_mul(1024))
            .ok()
    } else {
        None
    };
    let mut need_serial = true;
    if let Some(par_charge) = par_charge {
        let par_res =
            keep.par_chunks_mut(PAR_CHUNK_LEN)
                .enumerate()
                .try_for_each(|(piece_idx, piece)| {
                    let piece_start = piece_idx * PAR_CHUNK_LEN;
                    for (sub_idx, chunk) in piece.chunks_mut(CHUNK_LEN).enumerate() {
                        let start = piece_start + sub_idx * CHUNK_LEN;
                        eval_chunk(&compiled, ctx, t, exprs, &fallback, counters, start, chunk)?;
                    }
                    Ok::<(), crate::Error>(())
                });
        drop(par_charge);
        match par_res {
            Ok(()) => need_serial = false,
            Err(crate::Error::BudgetExceeded(b))
                if matches!(
                    b.kind,
                    crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
                ) && !ctx.has_memory_failure() =>
            {
                // Optional parallel worker scratch starved a fallback chunk's `var_map`
                // reservation; retry serially now that `par_charge` has been released.
                need_serial = true;
            }
            Err(err) => return Err(err),
        }
    }
    if need_serial {
        for (chunk_idx, chunk) in keep.chunks_mut(CHUNK_LEN).enumerate() {
            let start = chunk_idx * CHUNK_LEN;
            eval_chunk(&compiled, ctx, t, exprs, &fallback, counters, start, chunk)?;
        }
    }
    ctx.check()?;
    Ok(Some(keep))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::expr::ArithOp;
    use crate::sparql::{Optimizations, QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use oxrdf::vocab::xsd;
    use oxrdf::{Literal, NamedNode, Term};

    pub(super) fn make_ctx() -> (Store, Ctx) {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        (store, ctx)
    }

    pub(super) fn parse_filter(ctx: &Ctx, filter_body: &str) -> Vec<Expr> {
        let q = format!(
            "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> \
             PREFIX ex: <http://ex.org/> \
             SELECT * WHERE {{ ?x ?y ?z . FILTER({filter_body}) }}"
        );
        let parsed = spargebra::SparqlParser::new()
            .parse_query(&q)
            .expect("valid SPARQL test query");
        let spargebra::Query::Select { pattern, .. } = parsed else {
            panic!("expected SELECT");
        };
        fn find_filter(
            p: &spargebra::algebra::GraphPattern,
        ) -> Option<&spargebra::algebra::Expression> {
            match p {
                spargebra::algebra::GraphPattern::Filter { expr, .. } => Some(expr),
                spargebra::algebra::GraphPattern::Project { inner, .. } => find_filter(inner),
                _ => None,
            }
        }
        let expr = find_filter(&pattern).expect("filter expression");
        let subst = rustc_hash::FxHashMap::default();
        let compiler = super::super::expr::Compiler {
            ctx,
            subst: &subst,
            exists: &|_| unreachable!(),
        };
        vec![compiler.compile(expr)]
    }

    pub(super) fn table_from_cols(vars: Vec<VarId>, cols: Vec<Vec<Id>>) -> Table {
        let len = cols.first().map_or(0, Vec::len);
        assert!(cols.iter().all(|c| c.len() == len));
        Table {
            vars,
            cols,
            len,
            sorted: Vec::new(),
        }
    }

    /// Run `try_filter_mask` and compare bit-for-bit against forced scalar `evaluate_mask_scalar`.
    /// Returns `(fast_hit, fast_chunks, fallback_chunks)`.
    fn assert_matches_scalar(
        ctx: &Ctx,
        t: &Table,
        exprs: &[Expr],
        label: &str,
    ) -> (bool, usize, usize) {
        let counters = ChunkCounters::default();
        let expected = super::super::exec::evaluate_mask_scalar(ctx, t, exprs)
            .unwrap_or_else(|e| panic!("scalar eval failed ({label}): {e}"));
        let fast = try_filter_mask_counted(ctx, t, exprs, &counters)
            .unwrap_or_else(|e| panic!("colfilter failed ({label}): {e}"));
        let fast_chunks = counters.fast.load(AtomicOrdering::Relaxed);
        let fallback_chunks = counters.fallback.load(AtomicOrdering::Relaxed);
        if let Some(actual) = fast {
            assert_eq!(actual, expected, "mismatch vs scalar for {label}");
            (true, fast_chunks, fallback_chunks)
        } else {
            (false, fast_chunks, fallback_chunks)
        }
    }

    #[test]
    fn pure_inline_integers_and_i64_boundaries() {
        let (_s, ctx) = make_ctx();
        let vx = ctx.var("x");
        let vy = ctx.var("y");
        let inline_min = -(1i64 << (PAYLOAD_BITS - 1));
        let inline_max = (1i64 << (PAYLOAD_BITS - 1)) - 1;
        let samples = [
            inline_min,
            inline_min + 1,
            -1_000_000,
            -42,
            -1,
            0,
            1,
            42,
            100,
            1_000_000,
            inline_max - 1,
            inline_max,
        ];
        let mut col_x = Vec::with_capacity(2400);
        let mut col_y = Vec::with_capacity(2400);
        for i in 0..2400usize {
            let a = samples[i % samples.len()];
            let b = samples[(i * 7 + 3) % samples.len()];
            col_x.push(Id::from_i64(a).unwrap());
            col_y.push(Id::from_i64(b).unwrap());
        }
        let t = table_from_cols(vec![vx, vy], vec![col_x, col_y]);

        let filters = [
            "?x = 42",
            "?x != 42",
            "?x < 42",
            "?x <= 42",
            "?x > -42",
            "?x >= -42",
            "42 > ?x",
            "-42 <= ?x",
            "?x >= -42 && ?x <= 100",
            "?x > -42 && ?x < 100",
            "?x > 100 && ?x < -42",
            "?x = -42 || ?x = 42 || ?x = 0",
            "!(?x >= 0 && ?x <= 42)",
            "?x < ?y",
            "?x <= ?y",
            "?x > ?y",
            "?x >= ?y",
            "?x = ?y",
            "?x != ?y",
            "?x",
            "!?x",
            "?x IN (-42, 0, 42, 100)",
            "?x NOT IN (-42, 0, 42)",
            "?x = 9223372036854775807",
            "?x < 9223372036854775807",
            "?x > 9223372036854775807",
            "?x >= -9223372036854775808",
            "?x <= -9223372036854775808",
            "?x < -9223372036854775808",
            "?x > -9223372036854775808 && ?x < 9223372036854775807",
            "?x = \"042\"^^xsd:integer",
            "?x > \"-0001\"^^xsd:integer",
            "(?x > 0 && ?y < 0) || (?x < 0 && ?y > 0)",
        ];
        for f in filters {
            let exprs = parse_filter(&ctx, f);
            let (used, fast, fb) = assert_matches_scalar(&ctx, &t, &exprs, f);
            assert!(used, "expected fast kernel for {f}");
            assert_eq!(fast, 3, "expected 3 fast chunks for {f}");
            assert_eq!(fb, 0, "expected 0 fallback chunks for {f}");
        }

        // BigInteger constant and numeric promotion against double must still match scalar.
        for f in [
            "?x < 99999999999999999999999999999",
            "?x = 42.0e0",
            "?x > 42.5e0",
        ] {
            let exprs = parse_filter(&ctx, f);
            let (used, _, _) = assert_matches_scalar(&ctx, &t, &exprs, f);
            assert!(!used, "expected scalar path for {f}");
        }
    }

    #[test]
    fn mixed_chunk_boundaries_preserve_scalar_errors() {
        let (_s, ctx) = make_ctx();
        let x = ctx.var("x");
        let mut values = vec![Id::from_f64(1.0).unwrap(); 4 * CHUNK_LEN + 1];
        values[CHUNK_LEN - 1] = Id::from_f64(-0.0).unwrap();
        values[CHUNK_LEN] = Id::from_f64(f64::NAN).unwrap();
        values[3 * CHUNK_LEN] = Id::UNDEF;
        let t = table_from_cols(vec![x], vec![values]);
        for f in ["?x = 0.0e0", "?x > 0.0e0", "!(?x < 0.0e0)"] {
            let (used, fast, fallback) = assert_matches_scalar(&ctx, &t, &parse_filter(&ctx, f), f);
            assert!(used && fast > 0 && fallback > 0, "{f}: {fast}/{fallback}");
        }
    }

    #[test]
    fn doubles_clean_and_special_ieee_values() {
        let (_s, ctx) = make_ctx();
        let vx = ctx.var("x");
        let vy = ctx.var("y");
        let clean_vals = [
            f64::NEG_INFINITY,
            -65536.5,
            -1.5,
            0.0,
            f64::from_bits(0x10),
            0.25,
            1.5,
            65536.5,
            f64::INFINITY,
        ];
        let mut col_x = Vec::with_capacity(2100);
        let mut col_y = Vec::with_capacity(2100);
        for i in 0..2100usize {
            col_x.push(Id::from_f64(clean_vals[i % clean_vals.len()]).unwrap());
            col_y.push(Id::from_f64(clean_vals[(i * 5 + 1) % clean_vals.len()]).unwrap());
        }
        let clean_table = table_from_cols(vec![vx, vy], vec![col_x.clone(), col_y.clone()]);

        let clean_filters = [
            "?x = 1.5e0",
            "?x != 1.5e0",
            "?x < 0.1e0",
            "?x <= 1.5e0",
            "?x > -1.5e0",
            "?x >= 0.0e0",
            "?x >= -1.5e0 && ?x < 1.5e0",
            "?x > -1.5e0 && ?x <= 1.5e0",
            "?x < ?y",
            "?x <= ?y",
            "?x = ?y",
            "?x != ?y",
            "?x",
            "!?x",
            "?x = \"INF\"^^xsd:double",
            "?x > \"-INF\"^^xsd:double",
            "?x IN (0.0e0, 1.5e0, -1.5e0)",
        ];
        for f in clean_filters {
            let exprs = parse_filter(&ctx, f);
            let (used, fast, fb) = assert_matches_scalar(&ctx, &clean_table, &exprs, f);
            assert!(used, "expected fast kernel for clean double filter {f}");
            assert_eq!(fast, 3, "expected 3 fast chunks for {f}");
            assert_eq!(fb, 0, "expected 0 fallback chunks for {f}");
        }

        // Inject NaN and -0.0 into chunk 1 only: chunk 0 and chunk 2 must stay fast,
        // while chunk 1 falls back to exact scalar evaluation.
        let mut dirty_x = col_x;
        let mut dirty_y = col_y;
        dirty_x[CHUNK_LEN + 5] = Id::from_f64(f64::NAN).unwrap();
        dirty_x[CHUNK_LEN + 6] = Id::from_f64(-0.0).unwrap();
        dirty_y[CHUNK_LEN + 5] = Id::from_f64(f64::NAN).unwrap();
        dirty_y[CHUNK_LEN + 6] = Id::from_f64(0.0).unwrap();
        let dirty_table = table_from_cols(vec![vx, vy], vec![dirty_x, dirty_y]);

        let special_filters = [
            "?x = 0.0e0",
            "?x != 0.0e0",
            "?x < 0.0e0",
            "?x <= 0.0e0",
            "?x > 0.0e0",
            "?x >= 0.0e0",
            "!(?x < 1.5e0)",
            "?x = ?y",
            "?x != ?y",
            "?x < ?y",
            "?x <= ?y",
            "?x",
            "!?x",
            "?x = \"-0.0\"^^xsd:double",
            "?x = \"NaN\"^^xsd:double",
            "?x != \"NaN\"^^xsd:double",
            "sameTerm(?x, ?y)",
            "!sameTerm(?x, ?y)",
            "sameTerm(?x, 0.0e0)",
            "sameTerm(?x, \"-0.0\"^^xsd:double)",
            "sameTerm(?x, \"NaN\"^^xsd:double)",
        ];
        for f in special_filters {
            let exprs = parse_filter(&ctx, f);
            assert_matches_scalar(&ctx, &dirty_table, &exprs, f);
        }

        // Specifically assert mixed fast + fallback chunks on `?x = 0.0e0`.
        let exprs = parse_filter(&ctx, "?x = 0.0e0");
        let (used, fast, fb) = assert_matches_scalar(&ctx, &dirty_table, &exprs, "?x = 0.0e0");
        assert!(used);
        assert_eq!(fast, 2, "chunks 0 and 2 should use fast kernel");
        assert_eq!(fb, 1, "chunk 1 with NaN/-0.0 should fall back to scalar");
    }

    #[test]
    fn booleans_and_calendar_timezones() {
        let (_s, ctx) = make_ctx();
        let vx = ctx.var("x");
        let vy = ctx.var("y");

        // Pure inline booleans.
        let bx: Vec<Id> = (0..1500).map(|i| Id::from_bool(i % 2 == 0)).collect();
        let by: Vec<Id> = (0..1500).map(|i| Id::from_bool(i % 3 == 0)).collect();
        let bt = table_from_cols(vec![vx, vy], vec![bx, by]);
        for f in [
            "?x",
            "!?x",
            "?x = true",
            "?x != false",
            "?x < ?y",
            "?x <= ?y",
            "?x = ?y",
            "?x != ?y",
            "?x && !?y",
            "?x || ?y",
        ] {
            let exprs = parse_filter(&ctx, f);
            let (used, fast, fb) = assert_matches_scalar(&ctx, &bt, &exprs, f);
            assert!(used && fast == 2 && fb == 0, "{f}: ({used}, {fast}, {fb})");
        }

        // Homogeneous UTC dateTimes.
        let dts_z: Vec<Id> = [
            "-0010-01-01T00:00:00Z",
            "-0010-02-01T00:00:00Z",
            "2024-01-01T00:00:00Z",
            "2024-01-01T00:00:00.5Z",
            "2024-02-29T12:30:00Z",
            "2025-12-31T23:59:59.999Z",
        ]
        .into_iter()
        .map(|s| crate::id::inline_literal(s, xsd::DATE_TIME.as_str()).unwrap())
        .collect();
        let dx: Vec<Id> = (0..1500).map(|i| dts_z[i % dts_z.len()]).collect();
        let dy: Vec<Id> = (0..1500)
            .map(|i| dts_z[(i * 3 + 1) % dts_z.len()])
            .collect();
        let dt_table = table_from_cols(vec![vx, vy], vec![dx.clone(), dy.clone()]);
        for f in [
            "?x >= \"2024-01-01T00:00:00Z\"^^xsd:dateTime && ?x < \"2025-01-01T00:00:00Z\"^^xsd:dateTime",
            "?x = \"2024-01-01T00:00:00.5Z\"^^xsd:dateTime",
            "?x != \"2024-02-29T12:30:00Z\"^^xsd:dateTime",
            "?x < ?y",
            "?x <= ?y",
            "?x = ?y",
            "?x != ?y",
        ] {
            let exprs = parse_filter(&ctx, f);
            let (used, fast, fb) = assert_matches_scalar(&ctx, &dt_table, &exprs, f);
            assert!(used && fast == 2 && fb == 0, "{f}: ({used}, {fast}, {fb})");
        }

        // Mixed timezones (Z, +02:00, and floating/no-timezone): must fall back accurately
        // including indeterminate comparisons within 14 hours.
        let mut mixed_dx = dx;
        mixed_dx[10] =
            crate::id::inline_literal("2024-01-01T02:00:00+02:00", xsd::DATE_TIME.as_str())
                .unwrap();
        mixed_dx[11] =
            crate::id::inline_literal("2024-01-01T01:00:00", xsd::DATE_TIME.as_str()).unwrap();
        let mixed_dt_table = table_from_cols(vec![vx, vy], vec![mixed_dx, dy]);
        for f in [
            "?x = \"2024-01-01T00:00:00Z\"^^xsd:dateTime",
            "?x != \"2024-01-01T00:00:00Z\"^^xsd:dateTime",
            "?x < \"2024-01-01T00:00:00Z\"^^xsd:dateTime",
            "?x >= \"2024-01-01T00:00:00Z\"^^xsd:dateTime",
            "?x = ?y",
            "?x < ?y",
            "!(?x = \"2024-01-01T00:00:00Z\"^^xsd:dateTime)",
        ] {
            let exprs = parse_filter(&ctx, f);
            let (used, fast, fb) = assert_matches_scalar(&ctx, &mixed_dt_table, &exprs, f);
            assert!(used && fast == 1 && fb == 1, "{f}: ({used}, {fast}, {fb})");
        }
    }

    #[test]
    fn mixed_tags_undef_and_three_valued_logic_with_errors() {
        let (_s, ctx) = make_ctx();
        let vx = ctx.var("x");
        let vy = ctx.var("y");
        let iri_a = ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked(
            "http://ex.org/a",
        )));
        let iri_b = ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked(
            "http://ex.org/b",
        )));
        let str_id = ctx.intern_term(&Term::Literal(Literal::new_simple_literal("hello")));
        let bad_int = ctx.intern_term(&Term::Literal(Literal::new_typed_literal(
            "bad",
            xsd::INTEGER,
        )));
        let noncanon_bool = ctx.intern_term(&Term::Literal(Literal::new_typed_literal(
            "1",
            xsd::BOOLEAN,
        )));
        let dec_id = crate::id::inline_literal("42.5", xsd::DECIMAL.as_str()).unwrap();

        let mix = [
            Id::from_i64(0).unwrap(),
            Id::from_i64(5).unwrap(),
            Id::from_i64(10).unwrap(),
            Id::UNDEF,
            Id::from_f64(10.0).unwrap(),
            Id::from_f64(f64::NAN).unwrap(),
            Id::from_f64(-0.0).unwrap(),
            Id::from_bool(true),
            Id::from_bool(false),
            iri_a,
            iri_b,
            str_id,
            bad_int,
            noncanon_bool,
            dec_id,
            Id::bnode(1),
            Id::bnode(2),
        ];
        let mut col_x = Vec::new();
        let mut col_y = Vec::new();
        for &a in &mix {
            for &b in &mix {
                col_x.push(a);
                col_y.push(b);
            }
        }
        let t = table_from_cols(vec![vx, vy], vec![col_x, col_y]);

        let filters = [
            "?x > 5 || ?y = 10",
            "?x > 5 && ?y = 10",
            "!(?x > 5 && ?y = 10)",
            "!(?x > 5 || ?y = 10)",
            "?x = <http://ex.org/a>",
            "?x != <http://ex.org/a>",
            "?x = <http://ex.org/a> || ?y = 5",
            "?x != <http://ex.org/a> && BOUND(?y)",
            "!BOUND(?x) || ?x > 5",
            "BOUND(?x) && ?x != 5",
            "?x = ?y",
            "?x != ?y",
            "?x < ?y",
            "sameTerm(?x, ?y)",
            "!sameTerm(?x, ?y)",
            "?x IN (5, 10)",
            "?x NOT IN (5, 10)",
            "?x IN (<http://ex.org/a>, 5)",
            "?x NOT IN (<http://ex.org/a>, 5)",
            "?x IN ()",
            "?x NOT IN ()",
            "?x > 5 || (1 / 0 = 1)",
            "?x > 5 && (1 / 0 = 1)",
            "!(?x > 5 && (1 / 0 = 1))",
            "!(?x > 5 || (1 / 0 = 1))",
        ];
        for f in filters {
            let exprs = parse_filter(&ctx, f);
            assert_matches_scalar(&ctx, &t, &exprs, f);
        }

        // Also test multi-conjunct slices where one conjunct has `1/0`.
        let div_zero = Expr::Eq(
            Box::new(Expr::Arith(
                Box::new(Expr::Const(Id::from_i64(1).unwrap())),
                Box::new(Expr::Const(Id::from_i64(0).unwrap())),
                ArithOp::Div,
            )),
            Box::new(Expr::Const(Id::from_i64(1).unwrap())),
        );
        let gt_five = Expr::Cmp(
            Box::new(Expr::Var(vx)),
            Box::new(Expr::Const(Id::from_i64(5).unwrap())),
            CmpOp::Gt,
        );
        assert_matches_scalar(
            &ctx,
            &t,
            &[gt_five.clone(), div_zero.clone()],
            "conjunct with 1/0",
        );
        assert_matches_scalar(
            &ctx,
            &t,
            &[Expr::Or(Box::new(gt_five), Box::new(div_zero))],
            "disjunction with 1/0",
        );
    }

    #[test]
    fn empty_single_row_and_unit_tables() {
        let (_s, ctx) = make_ctx();
        let vx = ctx.var("x");

        // Empty table.
        let empty = Table::empty(vec![vx]);
        let exprs = parse_filter(&ctx, "?x > 10 && ?x < 20");
        let (used, _, _) = assert_matches_scalar(&ctx, &empty, &exprs, "empty table");
        assert!(used);

        // Single-row tables across inline, NaN, -0.0, UNDEF.
        for id in [
            Id::from_i64(15).unwrap(),
            Id::from_i64(5).unwrap(),
            Id::from_f64(f64::NAN).unwrap(),
            Id::from_f64(-0.0).unwrap(),
            Id::UNDEF,
        ] {
            let single = table_from_cols(vec![vx], vec![vec![id]]);
            for f in [
                "?x > 10 && ?x < 20",
                "?x = 0.0e0",
                "?x != 0.0e0",
                "!BOUND(?x) || ?x > 10",
            ] {
                let exprs = parse_filter(&ctx, f);
                assert_matches_scalar(&ctx, &single, &exprs, f);
            }
        }

        // Zero-column unit table with BOUND / constant boolean.
        let unit = Table::unit();
        for f in [
            "true",
            "false",
            "BOUND(?x)",
            "!BOUND(?x)",
            "!BOUND(?x) && true",
        ] {
            let exprs = parse_filter(&ctx, f);
            let (used, _, _) = assert_matches_scalar(&ctx, &unit, &exprs, f);
            assert!(used, "unit table should compile {f}");
        }
    }

    #[test]
    fn parallel_table_and_cancellation() {
        let (_s, ctx) = make_ctx();
        let vx = ctx.var("x");
        let vy = ctx.var("y");
        let n = PAR_THRESHOLD + 5_000;
        let mut col_x: Vec<Id> = (0..n as i64).map(|i| Id::from_i64(i).unwrap()).collect();
        let col_y: Vec<Id> = (0..n as i64)
            .map(|i| Id::from_i64(n as i64 - i).unwrap())
            .collect();
        // Put one UNDEF in the middle chunk to exercise parallel mixed fast + fallback.
        col_x[CHUNK_LEN * 5 + 17] = Id::UNDEF;
        let t = table_from_cols(vec![vx, vy], vec![col_x, col_y]);

        let exprs = parse_filter(&ctx, "(?x >= 100 && ?x < ?y) || !BOUND(?x)");
        let (used, fast, fb) = assert_matches_scalar(&ctx, &t, &exprs, "parallel mixed");
        assert!(used);
        assert!(fast > 10, "expected many fast chunks, got {fast}");
        assert_eq!(fb, 1, "expected exactly 1 fallback chunk");

        let counters = ChunkCounters::default();
        try_filter_mask_counted(&ctx, &t, &exprs, &counters)
            .unwrap()
            .unwrap();
        assert_eq!(counters.scalar_rows.load(AtomicOrdering::Relaxed), 1);

        // Cancellation must be honored promptly.
        ctx.cancel.store(true, AtomicOrdering::Relaxed);
        let err = try_filter_mask(&ctx, &t, &exprs).unwrap_err();
        assert!(matches!(err, crate::Error::Cancelled));
    }

    #[test]
    fn end_to_end_queries_agree_with_optimizations_off() {
        let s = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from(
            "@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
        );
        for i in 0..2500i64 {
            ttl.push_str(&format!(
                "ex:s{i} ex:i {} ; ex:j {} ; ex:d \"{}e0\"^^xsd:double ; ex:b {} ; ex:t \"2024-01-{:02}T{:02}:00:00Z\"^^xsd:dateTime .\n",
                i - 1000,
                (i * 3) % 2500 - 1000,
                (i as f64) * 0.5 - 500.0,
                if i % 2 == 0 { "true" } else { "false" },
                1 + (i % 28),
                i % 24,
            ));
        }
        // Add NaN, -0.0, and mixed timezone rows.
        ttl.push_str(
            "ex:snan ex:d \"NaN\"^^xsd:double ; ex:i 1 .\n\
             ex:sneg0 ex:d \"-0.0\"^^xsd:double ; ex:i 0 .\n\
             ex:stz ex:t \"2024-01-05T02:00:00+02:00\"^^xsd:dateTime .\n",
        );
        s.load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        let snap = s.snapshot();

        let queries = [
            "PREFIX ex: <http://ex.org/> SELECT ?s WHERE { ?s ex:i ?i ; ex:j ?j FILTER(?i < ?j && ?i >= -100 && ?i <= 500) }",
            "PREFIX ex: <http://ex.org/> SELECT ?s WHERE { ?s ex:d ?d FILTER(?d >= -10.5e0 && ?d < 25.5e0) }",
            "PREFIX ex: <http://ex.org/> SELECT ?s WHERE { ?s ex:d ?d FILTER(?d = 0.0e0 || ?d != 0.0e0) }",
            "PREFIX ex: <http://ex.org/> SELECT ?s WHERE { ?s ex:b ?b ; ex:i ?i FILTER(?b && ?i != 0) }",
            "PREFIX ex: <http://ex.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> SELECT ?s WHERE { ?s ex:t ?t FILTER(?t >= \"2024-01-05T00:00:00Z\"^^xsd:dateTime && ?t < \"2024-01-10T00:00:00Z\"^^xsd:dateTime) }",
            "PREFIX ex: <http://ex.org/> SELECT ?s ?i WHERE { ?s ex:i ?i OPTIONAL { ?s ex:j ?j FILTER(?j > ?i) } FILTER(!BOUND(?j) || ?i > 0) }",
        ];
        for q in queries {
            let run = |opt: Optimizations| -> Vec<String> {
                let r = query(
                    snap.clone(),
                    q,
                    &QueryOptions {
                        optimizations: Some(opt),
                        no_cache: true,
                        ..Default::default()
                    },
                )
                .unwrap();
                let mut rows: Vec<String> = r
                    .test_application_rows()
                    .into_iter()
                    .map(|row| {
                        row.into_iter()
                            .map(|t| t.map_or("UNDEF".to_string(), |t| t.to_string()))
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .collect();
                rows.sort();
                rows
            };
            assert_eq!(run(Optimizations::ALL), run(Optimizations::NONE), "{q}");
        }
    }

    #[test]
    fn parallel_scratch_starvation_retries_serially_under_tight_budget() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let vx = ctx.var("x");
        // Register enough variables so `var_map` needs a meaningful charge.
        for i in 0..64 {
            ctx.var(&format!("pad_{i}"));
        }
        let n = PAR_THRESHOLD + 4096;
        let mut col_x: Vec<Id> = (0..n as i64).map(|i| Id::from_i64(i).unwrap()).collect();
        // Force one fallback chunk so `FallbackMap::get` must charge `var_map`.
        col_x[CHUNK_LEN * 2 + 7] = Id::UNDEF;
        let t = table_from_cols(vec![vx], vec![col_x]);
        let exprs = parse_filter(&ctx, "?x >= 100 && ?x < 5000");

        let expected = super::super::exec::evaluate_mask_scalar(&ctx, &t, &exprs).unwrap();

        let par_bytes = (rayon::current_num_threads() as u64).saturating_mul(1024);

        // Tight budget: enough for `par_charge` alone AND enough for `var_map` alone,
        // but NOT enough for both at the same time. Releasing `par_charge` and retrying
        // serially must succeed instead of failing with BudgetExceeded.
        let mut tight = Ctx::new(store.snapshot());
        let tvx = tight.var("x");
        assert_eq!(tvx, vx);
        for i in 0..64 {
            tight.var(&format!("pad_{i}"));
        }
        let var_map_bytes =
            (tight.nvars() as u64).saturating_mul(std::mem::size_of::<Option<usize>>() as u64);
        let tight_limit = par_bytes.max(var_map_bytes) + var_map_bytes / 2;
        assert!(tight_limit >= var_map_bytes);
        assert!(tight_limit < par_bytes + var_map_bytes);
        tight.mem_limit = tight_limit;
        let tight = std::sync::Arc::new(tight);
        tight.attach_owner();

        let actual = try_filter_mask(&tight, &t, &exprs)
            .expect("releasing optional parallel scratch should let serial fallback succeed")
            .expect("columnar kernel should handle homogeneous table with single UNDEF chunk");
        assert_eq!(actual, expected);

        // Truly insufficient budget (smaller than `var_map` itself) must still report BudgetExceeded.
        let mut too_small = Ctx::new(store.snapshot());
        too_small.var("x");
        for i in 0..64 {
            too_small.var(&format!("pad_{i}"));
        }
        too_small.mem_limit = var_map_bytes / 2;
        let too_small = std::sync::Arc::new(too_small);
        too_small.attach_owner();
        let err = try_filter_mask(&too_small, &t, &exprs).unwrap_err();
        assert!(matches!(err, crate::Error::BudgetExceeded(_)));
    }

    #[test]
    fn wide_filter_caps_atoms_and_honors_cancellation_in_compile() {
        let (_s, ctx) = make_ctx();
        let vx = ctx.var("x");
        let col_x: Vec<Id> = (0..128i64).map(|i| Id::from_i64(i).unwrap()).collect();
        let t = table_from_cols(vec![vx], vec![col_x]);

        // Wide top-level conjunct slice exceeding MAX_ATOMS must bail out cleanly.
        let wide_slice: Vec<Expr> = (0..=MAX_ATOMS as i64)
            .map(|k| {
                Expr::Cmp(
                    Box::new(Expr::Var(vx)),
                    Box::new(Expr::Const(Id::from_i64(k - 100).unwrap())),
                    CmpOp::Ge,
                )
            })
            .collect();
        assert!(
            try_filter_mask(&ctx, &t, &wide_slice).unwrap().is_none(),
            "wide conjunct slice above MAX_ATOMS must fall back to scalar"
        );
        assert_eq!(
            super::super::exec::filter_mask(&ctx, &t, &wide_slice).unwrap(),
            super::super::exec::evaluate_mask_scalar(&ctx, &t, &wide_slice).unwrap()
        );

        // Balanced binary AND tree with MAX_ATOMS + 1 leaves (shallow depth < MAX_DEPTH)
        // must also bail out cleanly via the atom cap.
        fn balanced_and(items: &[Expr]) -> Expr {
            if items.len() == 1 {
                return items[0].clone();
            }
            let mid = items.len() / 2;
            Expr::And(
                Box::new(balanced_and(&items[..mid])),
                Box::new(balanced_and(&items[mid..])),
            )
        }
        let wide_tree = vec![balanced_and(&wide_slice)];
        assert!(
            try_filter_mask(&ctx, &t, &wide_tree).unwrap().is_none(),
            "balanced wide AND tree above MAX_ATOMS must fall back to scalar"
        );
        assert_eq!(
            super::super::exec::filter_mask(&ctx, &t, &wide_tree).unwrap(),
            super::super::exec::evaluate_mask_scalar(&ctx, &t, &wide_tree).unwrap()
        );

        // Cancelled context must fail during compilation even on wide expressions.
        ctx.cancel.store(true, AtomicOrdering::Relaxed);
        let err = try_filter_mask(&ctx, &t, &wide_tree).unwrap_err();
        assert!(matches!(err, crate::Error::Cancelled));
    }

    #[test]
    fn opt_gate_disables_columnar_kernel_for_scalar_control() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        let vx = ctx.var("x");
        let col_x: Vec<Id> = (0..256i64).map(|i| Id::from_i64(i).unwrap()).collect();
        let t = table_from_cols(vec![vx], vec![col_x]);
        let exprs = parse_filter(&ctx, "?x >= 10 && ?x < 100");

        ctx.opt = Optimizations::NONE;
        assert!(
            try_filter_mask(&ctx, &t, &exprs).unwrap().is_none(),
            "Optimizations::NONE must bypass columnar kernel so control arms run scalar"
        );

        ctx.opt = Optimizations::ALL;
        let counters = ChunkCounters::default();
        let fast = try_filter_mask_counted(&ctx, &t, &exprs, &counters)
            .unwrap()
            .expect("Optimizations::ALL should run columnar kernel");
        assert_eq!(counters.fast.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(
            fast,
            super::super::exec::evaluate_mask_scalar(&ctx, &t, &exprs).unwrap()
        );
    }

    /// A store whose vocabulary holds IRIs, strings, tagged strings, triple terms and
    /// literals of unknown and ill-typed values, and the ids of those terms.
    fn stored_terms() -> (Store, Ctx, Vec<Id>, Vec<Id>) {
        let s = Store::in_memory(StoreOptions::default());
        s.load_base(&[Source::from_bytes(
            br#"@prefix ex: <http://ex.org/> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
                ex:a ex:p "a" , "b" , "ab" , "a"@en , "a"@EN , "a"@en--ltr , "a"^^ex:dt , "01"^^xsd:integer ,
                    "x"^^xsd:integer , <<( ex:a ex:p "a" )>> , <<( ex:a ex:p 1 )>> , ex:b , ex:c , _:b ."#
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        let ctx = Ctx::new(s.snapshot());
        let mut iris = Vec::new();
        let mut others = Vec::new();
        s.snapshot()
            .for_each_quad(|q| {
                match s.snapshot().quad_to_terms(q).unwrap().object {
                    Term::NamedNode(_) | Term::BlankNode(_) => iris.push(q[2]),
                    _ => others.push(q[2]),
                }
                Ok(())
            })
            .unwrap();
        iris.push(ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked(
            "http://ex.org/a",
        ))));
        // the parser may write both cases of a language tag as one term
        assert!(iris.len() == 4 && others.len() >= 10);
        others.extend([
            Id::from_i64(1).unwrap(),
            Id::from_f64(1.0).unwrap(),
            Id::from_f64(f64::NAN).unwrap(),
            Id::from_bool(true),
            // terms of the query alone
            ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked("urn:local"))),
            ctx.intern_term(&Term::Literal(Literal::new_simple_literal("local"))),
        ]);
        (s, ctx, iris, others)
    }

    /// Conjuncts that ids decide give the scalar answer over every pair of kinds of term,
    /// and one that some row does not let them decide is left whole.
    #[test]
    fn stored_terms_are_compared_by_id_where_ids_decide() {
        let (_s, ctx, iris, others) = stored_terms();
        let (vx, vy) = (ctx.var("x"), ctx.var("y"));
        let rows = 2 * super::super::exprcache::MIN_ROWS;
        let all: Vec<Id> = iris.iter().chain(&others).copied().collect();
        let cycle = |ids: &[Id], step: usize| -> Vec<Id> {
            (0..rows).map(|i| ids[i / step % ids.len()]).collect()
        };
        let with_undef = |mut ids: Vec<Id>| {
            ids[1000] = Id::UNDEF;
            ids
        };
        let atomic = table_from_cols(vec![vx, vy], vec![cycle(&iris, 1), cycle(&all, 4)]);
        let mixed = table_from_cols(
            vec![vx, vy],
            vec![cycle(&all, 1), with_undef(cycle(&all, all.len()))],
        );
        let holes = table_from_cols(
            vec![vx, vy],
            vec![with_undef(cycle(&iris, 1)), cycle(&iris, 4)],
        );
        let decides = |t: &Table, f: &str| -> bool {
            let exprs = parse_filter(&ctx, f);
            let expected = super::super::exec::evaluate_mask_scalar(&ctx, t, &exprs).unwrap();
            assert_matches_scalar(&ctx, t, &exprs, f);
            match decided(&ctx, t, &exprs).unwrap() {
                None => false,
                Some(Decided { mut keep, rest, .. }) => {
                    // the rest decides the rows that are left
                    if !rest.is_empty() {
                        let after =
                            super::super::exec::evaluate_mask_scalar(&ctx, t, &rest).unwrap();
                        keep.iter_mut().zip(after).for_each(|(k, a)| *k &= a);
                    }
                    assert_eq!(keep, expected, "{f}");
                    true
                }
            }
        };
        // one side holds IRIs and blank nodes alone, so equality is identity
        for f in [
            "?x = ?y",
            "?x != ?y",
            "?y = ?x",
            "!(?y != ?x)",
            "?x = ex:b || ?y != ?x",
        ] {
            assert!(decides(&atomic, f), "{f}");
        }
        // a string equals itself alone, and a filter drops errors as it drops rows
        for f in [
            "?x = \"a\"",
            "\"a\" = ?x",
            "!(!(?x = \"a\"))",
            "?x IN (\"a\", \"local\", \"absent\")",
            "?x = \"a\" || ?y = \"b\"",
            "?x = \"a\" && STRLEN(STR(?y)) > 1",
        ] {
            assert!(decides(&mixed, f), "{f}");
        }
        // the datatype of a value tells whether these are errors, and two literals or an
        // unbound value need the general evaluator
        for f in [
            "?x != \"a\"",
            "?x NOT IN (\"a\", \"b\")",
            "!(?x = \"a\")",
            "?x = \"a\"@en",
            "?x = \"a\"^^ex:dt",
            "?x = <<( ex:a ex:p 1.0 )>>",
            "?x = ?y",
            "?x != ?y",
            "?x < \"b\"",
            "?x = 1",
        ] {
            assert!(!decides(&mixed, f), "{f}");
        }
        for f in ["?x = ?y", "?x != ?y", "?x != ex:b"] {
            assert!(!decides(&holes, f), "{f}");
        }
        assert!(decides(&holes, "!BOUND(?x)"));
    }

    /// Large inputs are decided in parallel, one exceptional row declines the conjunct,
    /// a budget without room for the masks declines without a failure, and a cancelled
    /// query stops.
    #[test]
    fn decided_conjuncts_split_from_the_rest_at_any_size() {
        let (_s, ctx) = make_ctx();
        let (vx, vy) = (ctx.var("x"), ctx.var("y"));
        for n in [super::super::exprcache::MIN_ROWS, PAR_THRESHOLD + 5000] {
            let ints = |f: fn(i64) -> i64| -> Vec<Id> {
                (0..n as i64).map(|i| Id::from_i64(f(i)).unwrap()).collect()
            };
            let t = table_from_cols(vec![vx, vy], vec![ints(|i| i), ints(|i| i * 7 % 1000)]);
            let exprs = parse_filter(&ctx, "?x > ?y && STRLEN(STR(?x)) > 2 && ?y >= 10");
            let live = ctx.live_bytes();
            let split = decided(&ctx, &t, &exprs).unwrap().unwrap();
            assert_eq!(split.rest.len(), 1);
            // the copy of `STRLEN(STR(?x)) > 2` boxes both operands of its comparison
            assert!(split.rest_charge.bytes() >= 3 * size_of::<Expr>() as u64);
            assert_eq!(
                ctx.live_bytes() - live,
                split.mask_charge.bytes() + split.rest_charge.bytes()
            );
            let keep = split.keep.clone();
            drop(split);
            assert_eq!(ctx.live_bytes(), live);
            let expected: Vec<bool> = (0..n as i64)
                .map(|i| i > i * 7 % 1000 && i * 7 % 1000 >= 10)
                .collect();
            assert_eq!(keep, expected);

            let mut odd = t.clone();
            odd.cols[1][n - 3] = Id::from_f64(1.0).unwrap();
            assert!(decided(&ctx, &odd, &exprs).unwrap().is_none());
            let short = table_from_cols(vec![vx], vec![ints(|i| i)[..1000].to_vec()]);
            let gt = parse_filter(&ctx, "?x > 10");
            assert!(decided(&ctx, &short, &gt).unwrap().is_none());
        }
        let store = Store::in_memory(StoreOptions::default());
        // room for the masks and not for a copy of the other conjunct leaves the filter
        // whole
        let mut narrow = Ctx::new(store.snapshot());
        narrow.mem_limit = 2 * 4096 + 16;
        let vx = narrow.var("x");
        let t = table_from_cols(vec![vx], vec![vec![Id::from_i64(1).unwrap(); 4096]]);
        let both = parse_filter(&narrow, "?x > 0 && STRLEN(STR(?x)) > 2");
        assert!(decided(&narrow, &t, &both).unwrap().is_none());
        assert!(!narrow.has_memory_failure());
        assert!(
            decided(&narrow, &t, &parse_filter(&narrow, "?x > 0"))
                .unwrap()
                .is_some()
        );
        let mut tight = Ctx::new(store.snapshot());
        tight.mem_limit = 1024;
        let vx = tight.var("x");
        let t = table_from_cols(vec![vx], vec![vec![Id::from_i64(1).unwrap(); 4096]]);
        let gt = parse_filter(&tight, "?x > 0");
        assert!(decided(&tight, &t, &gt).unwrap().is_none());
        assert!(!tight.has_memory_failure());
        let vx = ctx.var("x");
        let t = table_from_cols(vec![vx], vec![vec![Id::from_i64(1).unwrap(); 4096]]);
        let gt = parse_filter(&ctx, "?x > 0");
        ctx.cancel.store(true, AtomicOrdering::Relaxed);
        assert!(matches!(
            decided(&ctx, &t, &gt),
            Err(crate::Error::Cancelled)
        ));
    }

    /// A conjunct whose evaluation can be observed keeps the filter whole, wherever it
    /// stands and however it is nested, since the rows that the other conjuncts drop would
    /// not reach it.
    #[test]
    fn observable_conjuncts_keep_the_filter_whole() {
        use crate::sparql::expr::Func;
        let (_s, ctx) = make_ctx();
        let vx = ctx.var("x");
        let t = table_from_cols(vec![vx], vec![vec![Id::from_i64(1).unwrap(); 4096]]);
        let gt = || parse_filter(&ctx, "?x > 5").remove(0);
        assert!(decided(&ctx, &t, &[gt()]).unwrap().is_some());
        let remove = || {
            Expr::Call(
                Func::Ext(crate::sparql::svcfn::CACHE_RM.to_string()),
                Vec::new(),
            )
        };
        for exprs in [
            vec![remove(), gt()],
            vec![gt(), remove()],
            vec![Expr::And(Box::new(remove()), Box::new(gt()))],
            vec![gt(), Expr::Not(Box::new(remove()))],
            parse_filter(&ctx, "?x > 5 && RAND() < 2"),
        ] {
            assert!(decided(&ctx, &t, &exprs).unwrap().is_none());
        }
    }

    /// Whole queries over joined columns agree with the reference evaluator, and with
    /// execution without optimizations, on terms of every kind and after an update.
    #[test]
    fn id_decided_queries_match_the_reference() {
        use super::super::opt_tests::{same_rows, update};
        let s = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        for i in 0..3000 {
            let term = [
                "\"a\"",
                "\"a\"@en",
                "\"b\"",
                "ex:o1",
                "7",
                "\"a\"^^ex:dt",
                "<<( ex:o1 ex:p \"a\" )>>",
            ][i % 7];
            ttl.push_str(&format!(
                "ex:s{i} ex:v {term} ; ex:n {} ; ex:to ex:o{} ; ex:from ex:o{} .\n",
                i % 50,
                i % 11,
                i % 13
            ));
            if i % 3 == 0 {
                ttl.push_str(&format!("ex:s{i} ex:w ex:o{} .\n", i % 5));
            }
        }
        s.load_base(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        for round in 0..2 {
            for text in [
                "SELECT ?s ?v WHERE { ?s ex:n ?n ; ex:v ?v FILTER(?v = \"a\" && ?n < 40) }",
                "SELECT ?s ?v WHERE { ?s ex:n ?n ; ex:v ?v FILTER(?v != \"a\") }",
                "SELECT ?s WHERE { ?s ex:to ?a ; ex:from ?b FILTER(?a != ?b) }",
                "SELECT ?s WHERE { ?s ex:to ?a ; ex:from ?b ; ex:v ?v FILTER(?a = ?b && CONTAINS(STR(?v), \"a\")) }",
                "SELECT ?s WHERE { ?s ex:to ?a ; ex:v ?v FILTER(?a = ?v) }",
                "SELECT ?s ?w WHERE { ?s ex:to ?a OPTIONAL { ?s ex:w ?w } FILTER(?a != ?w) }",
            ] {
                assert!(!same_rows(&s, text).is_empty(), "round {round}: {text}");
            }
            update(
                &s,
                "INSERT DATA { ex:new ex:n 3 ; ex:v \"a\" ; ex:to ex:fresh ; ex:from ex:fresh } ; \
                 DELETE WHERE { ex:s7 ?p ?o }",
            );
        }
    }
}

// The bounded exchange remains test-only until its crossover has been timed.
#[cfg(test)]
mod exchange;
