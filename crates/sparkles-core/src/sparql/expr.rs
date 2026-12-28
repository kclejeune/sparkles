//! Compiled SPARQL expressions and the function library (ARQ `expr` + `function`).

use super::charged::IdSet;
use super::ctx::{Ctx, TermKind};
use super::fnlib;
use super::table::{Table, VarId};
use super::value::{EvalResult, Num, NumOp, TypeError, Value, arith, compare, equals};
use crate::access::{Preparation, Reservation};
use crate::error::Result;
use crate::id::{Id, Tag};
use oxrdf::vocab::xsd;
use oxrdf::{Literal, NamedNode, Term};
use oxsdatatypes::*;
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::{Expression, Function, GraphPattern};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::str::FromStr;
use std::sync::Arc;

/// Pattern of an `EXISTS` / `NOT EXISTS`, evaluated by substitution (with memoization).
pub struct ExistsSpec {
    pattern: ExistsPattern,
    pub graph: super::plan::ActiveGraph,
    /// variables of the pattern that may be substituted from the outer row
    pub vars: Vec<VarId>,
    /// constants already substituted for some of `vars` where the EXISTS appears
    /// (initial bindings, filter equalities, the row of an enclosing EXISTS): the outer
    /// table no longer holds them as columns, but they are part of the outer solution.
    /// The request's own bindings come first
    pub bound: Vec<(VarId, Id)>,
    initial: Initial,
    pub memo: Mutex<FxHashMap<Vec<Id>, bool>>,
    /// The answer for a row that binds none of `vars`, which is the same for every such
    /// row. It is kept apart from `memo` because it costs no memory worth charging, so a
    /// cursor whose budget refuses `memo` still evaluates the pattern, and calls any
    /// SERVICE in it, once rather than once per row.
    unbound: std::sync::OnceLock<bool>,
    /// The pattern calls a SERVICE, so evaluating it again costs a remote request and
    /// `memo` keeps an answer even when the cursor's budget is low.
    calls_service: bool,
    /// The memory of `memo` in a cursor, which charges every entry to the query budget
    /// and stops memoizing when the budget has no room for another one.
    memo_charge: Mutex<Option<super::ctx::RetainedCharge>>,
    /// the key set answering the EXISTS for every outer row (see [`super::exists`])
    pub decor: super::exists::Decor,
    /// Cached unsubstituted plan and streaming verdicts, separate from `decor` so
    /// admission never mutates EXPLAIN notes or runtime decorrelation state.
    pub(super) plan_cache: super::exists::PlanCache,
    /// Native REDUCED / VALUES occurrences projected onto this spec's heap-pinned pattern.
    view_patterns: Option<Arc<RetainedViewPatterns>>,
    _held: BackingCredit,
}

enum BackingCredit {
    None,
    Reservation(Reservation),
    Retained(super::ctx::RetainedCharge),
    #[allow(dead_code)] // RAII lease held for Drop
    Lease(super::query_memory::QueryMemoryLease),
}

struct OrdinaryPattern {
    syntax: GraphPattern,
    bytes: u64,
    _charge: Option<super::ctx::RetainedCharge>,
}

/// Shared projected view-pattern occurrence set with its own backing credit, so
/// rebinding an [`ExistsSpec`] keeps the set charged for as long as any copy shares it.
pub(super) struct RetainedViewPatterns {
    patterns: super::viewsvc::ViewPatterns,
    bytes: u64,
    _charge: BackingCredit,
}

impl RetainedViewPatterns {
    pub(super) fn from_reservation(
        patterns: super::viewsvc::ViewPatterns,
        charge: Reservation,
    ) -> Self {
        let bytes = charge.bytes();
        Self {
            patterns,
            bytes,
            _charge: BackingCredit::Reservation(charge),
        }
    }

    pub(super) fn from_retained(
        patterns: super::viewsvc::ViewPatterns,
        bytes: u64,
        charge: Option<super::ctx::RetainedCharge>,
    ) -> Self {
        Self {
            patterns,
            bytes,
            _charge: charge.map_or(BackingCredit::None, BackingCredit::Retained),
        }
    }
}

/// Call `mark` with each of the request's own bindings that `pattern` reads anywhere, once
/// for each time it names the variable, and return whether `pattern` has a sub-select.
/// These bindings replace their variable everywhere in the query, also where a sub-select
/// hides it. `scoped` holds the variables of `subst` whose value comes from an outer
/// solution instead. The walk borrows the pattern and allocates nothing, so the storage
/// that `mark` fills is all that a caller admits. `check` polls for cancellation.
pub(super) fn visit_initial(
    ctx: &Ctx,
    pattern: &GraphPattern,
    subst: &FxHashMap<VarId, Id>,
    scoped: &FxHashSet<VarId>,
    check: &dyn Fn() -> Result<()>,
    mark: &mut dyn FnMut(VarId) -> Result<()>,
) -> Result<bool> {
    use super::walk::{Algebra, Visit, visit_algebra_in_order};
    let mut sub_select = false;
    if subst.keys().all(|v| scoped.contains(v)) {
        return Ok(sub_select);
    }
    let mut steps = 0usize;
    visit_algebra_in_order(Algebra::Pattern(pattern), |item| {
        sub_select |= matches!(item, Algebra::Pattern(GraphPattern::Project { .. }));
        let mut status = Ok(());
        super::enhancer::node_vars(item, &mut |name| {
            if status.is_err() {
                return;
            }
            steps += 1;
            if steps.is_multiple_of(256) {
                status = check();
            }
            if status.is_ok()
                && let Some(v) = ctx.find_var(name.as_str())
                && subst.contains_key(&v)
                && !scoped.contains(&v)
            {
                status = mark(v);
            }
        });
        status.map(|()| Visit::Continue)
    })?;
    Ok(sub_select)
}

/// The values of outer solutions among `subst`, for the variables `vars` of an EXISTS.
pub(super) fn outer_values<'a>(
    vars: impl IntoIterator<Item = &'a VarId>,
    subst: &FxHashMap<VarId, Id>,
    scoped: &FxHashSet<VarId>,
) -> impl Iterator<Item = (VarId, Id)> {
    let outer = vars.into_iter().filter(|v| scoped.contains(v));
    outer.filter_map(|v| subst.get(v).map(|id| (*v, *id)))
}

/// The request's own bindings among the substitutions of an [`ExistsSpec`].
#[derive(Clone, Copy, Default)]
pub(super) struct Initial {
    /// They are the first `count` of [`ExistsSpec::bound`].
    count: usize,
    /// Whether some of them can stand where the pattern's own variables do not show them,
    /// so that only a plan with the substitution answers the EXISTS.
    hidden: bool,
}

impl Initial {
    /// `marked` are the distinct variables that [`visit_initial`] found, `sub_select` is
    /// its answer, and `shown` tells whether an outer solution can substitute a variable.
    pub(super) fn new<'a>(
        mut marked: impl ExactSizeIterator<Item = &'a VarId>,
        sub_select: bool,
        shown: impl Fn(&VarId) -> bool,
    ) -> Self {
        let count = marked.len();
        let hidden = count > 0 && (sub_select || marked.any(|v| !shown(v)));
        Initial { count, hidden }
    }
}

enum ExistsPattern {
    // Arc-pinned so moving or sharing ExistsSpec keeps the root GraphPattern address stable.
    Ordinary(Arc<OrdinaryPattern>),
    Checked(Arc<super::checked_syntax::Pattern>),
}

impl ExistsSpec {
    fn spec_bytes(vars: usize, bound: usize) -> u64 {
        (size_of::<Self>() + 2 * size_of::<usize>())
            .saturating_add(vars.saturating_mul(size_of::<VarId>()))
            .saturating_add(bound.saturating_mul(size_of::<(VarId, Id)>())) as u64
    }

    fn ordinary_pattern_bytes(pattern: &GraphPattern) -> u64 {
        super::checked_layout::pattern_bytes(pattern)
            .saturating_add((size_of::<OrdinaryPattern>() + 2 * size_of::<usize>()) as u64)
    }

    pub fn new(
        pattern: GraphPattern,
        graph: super::plan::ActiveGraph,
        vars: Vec<VarId>,
        bound: Vec<(VarId, Id)>,
    ) -> ExistsSpec {
        let calls_service = super::cursor::calls_service(&pattern);
        let bytes = Self::ordinary_pattern_bytes(&pattern);
        Self::from_pattern(
            ExistsPattern::Ordinary(Arc::new(OrdinaryPattern {
                syntax: pattern,
                bytes,
                _charge: None,
            })),
            calls_service,
            graph,
            vars,
            bound,
            Initial::default(),
            None,
            BackingCredit::None,
        )
    }

    #[cfg(test)]
    pub(super) fn new_ordinary_charged(
        ctx: &Ctx,
        pattern: &GraphPattern,
        view_patterns: Option<&super::viewsvc::ViewPatterns>,
        graph: super::plan::ActiveGraph,
        vars: Vec<VarId>,
        bound: Vec<(VarId, Id)>,
    ) -> Result<ExistsSpec> {
        Self::new_ordinary_charged_with_admission(
            ctx,
            pattern,
            view_patterns,
            graph,
            vars,
            bound,
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn new_ordinary_charged_with_admission(
        ctx: &Ctx,
        pattern: &GraphPattern,
        view_patterns: Option<&super::viewsvc::ViewPatterns>,
        graph: super::plan::ActiveGraph,
        vars: Vec<VarId>,
        bound: Vec<(VarId, Id)>,
        admission: Option<&super::ctx::Charge<'_>>,
    ) -> Result<ExistsSpec> {
        ctx.check()?;
        let pattern_bytes = Self::ordinary_pattern_bytes(pattern);
        let pattern_charge = ctx.retained_charge(pattern_bytes)?;
        if pattern_charge.is_none()
            && let Some(held) = admission
        {
            held.add(pattern_bytes)?;
        }
        let owned = Arc::new(OrdinaryPattern {
            syntax: pattern.clone(),
            bytes: pattern_bytes,
            _charge: pattern_charge,
        });
        let projected = match view_patterns {
            Some(vp) => vp
                .project_retained(pattern, &owned.syntax, ctx, admission)?
                .map(|(projected, bytes, charge)| {
                    Arc::new(RetainedViewPatterns::from_retained(
                        projected, bytes, charge,
                    ))
                }),
            None => None,
        };
        let spec_bytes = Self::spec_bytes(vars.capacity(), bound.capacity());
        let spec_charge = ctx.retained_charge(spec_bytes)?;
        if spec_charge.is_none()
            && let Some(held) = admission
        {
            held.add(spec_bytes)?;
        }
        let calls_service = super::cursor::calls_service(&owned.syntax);
        Ok(Self::from_pattern(
            ExistsPattern::Ordinary(owned),
            calls_service,
            graph,
            vars,
            bound,
            Initial::default(),
            projected,
            spec_charge.map_or(BackingCredit::None, BackingCredit::Retained),
        ))
    }

    /// Compile an ordinary `EXISTS` spec from `pattern` and `subst`, reserving the
    /// syntax clone, deduplicated variable scratch, and spec vectors before allocating.
    pub(super) fn compile_ordinary_with_admission(
        ctx: &Ctx,
        pattern: &GraphPattern,
        view_patterns: Option<&super::viewsvc::ViewPatterns>,
        graph: super::plan::ActiveGraph,
        subst: &FxHashMap<VarId, Id>,
        scoped: &FxHashSet<VarId>,
        admission: Option<&super::ctx::Charge<'_>>,
    ) -> Result<ExistsSpec> {
        ctx.check()?;
        let pattern_bytes = Self::ordinary_pattern_bytes(pattern);
        let pattern_charge = ctx.retained_charge(pattern_bytes)?;
        let pattern_admission = if pattern_charge.is_none()
            && let Some(held) = admission
        {
            let part = held.part();
            part.add(pattern_bytes)?;
            Some(part)
        } else {
            None
        };
        let scratch = match admission {
            Some(held) => Some(held.part()),
            None if ctx.shared().is_some() => Some(ctx.charge(0)?),
            None => None,
        };
        let mut seen = super::exists::VarSet::new(scratch.as_ref());
        let mut steps = 0usize;
        super::plan::try_visit_pattern_vars(pattern, &mut |name| -> Result<()> {
            steps += 1;
            if steps.is_multiple_of(1024) {
                ctx.check()?;
            }
            seen.insert(ctx.var(name))
        })?;
        let mut marked = super::exists::VarSet::new(scratch.as_ref());
        let sub_select = visit_initial(ctx, pattern, subst, scoped, &|| ctx.check(), &mut |v| {
            marked.insert(v)
        })?;
        let initial = Initial::new(marked.ids.iter(), sub_select, |v| seen.ids.contains(v));
        let vars_len = seen.ids.len();
        let bound_len = initial.count + outer_values(&seen.ids, subst, scoped).count();
        let spec_bytes = Self::spec_bytes(vars_len, bound_len);
        let spec_charge = ctx.retained_charge(spec_bytes)?;
        let spec_admission = if spec_charge.is_none()
            && let Some(held) = admission
        {
            let part = held.part();
            part.add(spec_bytes)?;
            Some(part)
        } else {
            None
        };
        let mut vars = Vec::with_capacity(vars_len);
        vars.extend(seen.ids.iter().copied());
        drop(seen);
        vars.sort_unstable();
        let mut bound = Vec::with_capacity(bound_len);
        bound.extend(marked.ids.iter().map(|v| (*v, subst[v])));
        drop(marked);
        bound.sort_unstable_by_key(|b: &(VarId, Id)| b.0);
        bound.extend(outer_values(&vars, subst, scoped));
        drop(scratch);
        let actual_spec_bytes = Self::spec_bytes(vars.capacity(), bound.capacity());
        if actual_spec_bytes > spec_bytes {
            if let Some(mut charge) = spec_charge {
                charge.resize(actual_spec_bytes)?;
                // Re-bind below after moving out of the Option.
                return Self::finish_ordinary_compiled(
                    ctx,
                    pattern,
                    view_patterns,
                    graph,
                    vars,
                    bound,
                    initial,
                    admission,
                    pattern_bytes,
                    pattern_charge,
                    pattern_admission,
                    Some(charge),
                    spec_admission,
                );
            } else if let Some(part) = spec_admission.as_ref() {
                part.resize(actual_spec_bytes)?;
            }
        }
        Self::finish_ordinary_compiled(
            ctx,
            pattern,
            view_patterns,
            graph,
            vars,
            bound,
            initial,
            admission,
            pattern_bytes,
            pattern_charge,
            pattern_admission,
            spec_charge,
            spec_admission,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_ordinary_compiled(
        ctx: &Ctx,
        pattern: &GraphPattern,
        view_patterns: Option<&super::viewsvc::ViewPatterns>,
        graph: super::plan::ActiveGraph,
        vars: Vec<VarId>,
        bound: Vec<(VarId, Id)>,
        initial: Initial,
        admission: Option<&super::ctx::Charge<'_>>,
        pattern_bytes: u64,
        pattern_charge: Option<super::ctx::RetainedCharge>,
        mut pattern_admission: Option<super::ctx::Charge<'_>>,
        spec_charge: Option<super::ctx::RetainedCharge>,
        mut spec_admission: Option<super::ctx::Charge<'_>>,
    ) -> Result<ExistsSpec> {
        let owned = Arc::new(OrdinaryPattern {
            syntax: pattern.clone(),
            bytes: pattern_bytes,
            _charge: pattern_charge,
        });
        let projected = match view_patterns {
            Some(vp) => vp
                .project_retained(pattern, &owned.syntax, ctx, admission)?
                .map(|(projected, bytes, charge)| {
                    Arc::new(RetainedViewPatterns::from_retained(
                        projected, bytes, charge,
                    ))
                }),
            None => None,
        };
        if let Some(held) = admission {
            if pattern_admission.is_some() {
                held.adopt_charge(&mut pattern_admission)?;
            }
            if spec_admission.is_some() {
                held.adopt_charge(&mut spec_admission)?;
            }
        }
        let calls_service = super::cursor::calls_service(&owned.syntax);
        Ok(Self::from_pattern(
            ExistsPattern::Ordinary(owned),
            calls_service,
            graph,
            vars,
            bound,
            initial,
            projected,
            spec_charge.map_or(BackingCredit::None, BackingCredit::Retained),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn from_pattern(
        pattern: ExistsPattern,
        calls_service: bool,
        graph: super::plan::ActiveGraph,
        vars: Vec<VarId>,
        bound: Vec<(VarId, Id)>,
        initial: Initial,
        view_patterns: Option<Arc<RetainedViewPatterns>>,
        held: BackingCredit,
    ) -> Self {
        Self {
            pattern,
            calls_service,
            graph,
            vars,
            bound,
            initial,
            memo: Mutex::new(FxHashMap::default()),
            unbound: Default::default(),
            memo_charge: Mutex::new(None),
            decor: Default::default(),
            plan_cache: Default::default(),
            view_patterns,
            _held: held,
        }
    }

    pub(super) fn new_checked(
        pattern: Arc<super::checked_syntax::Pattern>,
        graph: super::plan::ActiveGraph,
        vars: Vec<VarId>,
        bound: Vec<(VarId, Id)>,
        initial: Initial,
        view_patterns: Option<Arc<RetainedViewPatterns>>,
        held: Reservation,
    ) -> Self {
        let calls_service = pattern.calls_service;
        Self::from_pattern(
            ExistsPattern::Checked(pattern),
            calls_service,
            graph,
            vars,
            bound,
            initial,
            view_patterns,
            BackingCredit::Reservation(held),
        )
    }

    pub(super) fn reserve_checked(
        preparation: &Preparation,
        vars: usize,
        bound: usize,
    ) -> Result<Reservation> {
        let bytes = vars
            .checked_mul(size_of::<VarId>())
            .and_then(|bytes| bytes.checked_add(size_of::<Self>() + 2 * size_of::<usize>()))
            .and_then(|bytes| bytes.checked_add(bound.checked_mul(size_of::<(VarId, Id)>())?))
            .ok_or_else(|| preparation.exhausted())?;
        preparation.reserve(bytes as u64)
    }

    /// The immutable algebra of this EXISTS, before per-row substitution.
    pub fn pattern(&self) -> &GraphPattern {
        match &self.pattern {
            ExistsPattern::Ordinary(pattern) => &pattern.syntax,
            ExistsPattern::Checked(pattern) => &pattern.syntax,
        }
    }

    /// Native REDUCED and VALUES occurrences projected onto [`Self::pattern`].
    pub(super) fn view_patterns(&self) -> Option<&super::viewsvc::ViewPatterns> {
        self.view_patterns.as_deref().map(|vp| &vp.patterns)
    }

    /// Bytes owned by this spec and its shared backing that are not already covered by
    /// an active [`RetainedCharge`] or [`Reservation`] (for `plan_bytes` when a spec was
    /// built before `ctx.attach_owner()`).
    pub(super) fn uncharged_retained_bytes(
        &self,
        seen_patterns: &mut FxHashSet<usize>,
        seen_view_patterns: &mut FxHashSet<usize>,
    ) -> u64 {
        let mut bytes = 0u64;
        if let ExistsPattern::Ordinary(pattern) = &self.pattern
            && pattern._charge.is_none()
            && seen_patterns.insert(Arc::as_ptr(pattern) as usize)
        {
            bytes = bytes.saturating_add(pattern.bytes);
        }
        if let Some(vp) = &self.view_patterns
            && matches!(vp._charge, BackingCredit::None)
            && seen_view_patterns.insert(Arc::as_ptr(vp) as usize)
        {
            bytes = bytes.saturating_add(vp.bytes);
        }
        if matches!(self._held, BackingCredit::None) {
            bytes = bytes.saturating_add(Self::spec_bytes(
                self.vars.capacity(),
                self.bound.capacity(),
            ));
        }
        bytes.saturating_add(self.plan_cache.uncharged_admit_bytes())
    }

    /// Memoize the answer for `key`, charging the entry first, in both accounting modes.
    /// The memo holds at most [`EXISTS_MEMO_ENTRIES`] entries and an eighth of the
    /// query's memory budget, and leaves the evaluation of later rows room to run. An
    /// entry that does not fit is not kept, and that key is evaluated again when it
    /// recurs. A pattern that calls a SERVICE keeps its entries while the budget can
    /// charge them, even below the quarter it otherwise leaves free, because a repeated
    /// evaluation is a repeated remote request. A context that was never shared keeps
    /// its entries uncharged (see [`Ctx::retained_charge`]).
    ///
    /// [`Ctx::retained_charge`]: super::ctx::Ctx::retained_charge
    fn remember(&self, ctx: &super::ctx::Ctx, key: Vec<Id>, found: bool) {
        // The key's heap allocation plus the map's slot, control byte and growth.
        let bytes = key.len() as u64 * 8 + 64;
        let mut charge = self.memo_charge.lock();
        let held = charge.as_ref().map_or(0, |c| c.bytes());
        if held.saturating_add(bytes) > ctx.mem_limit / 8
            || (!self.calls_service && ctx.memory_remaining() < ctx.mem_limit / 4)
        {
            return;
        }
        let mut memo = self.memo.lock();
        if memo.len() >= EXISTS_MEMO_ENTRIES {
            return;
        }
        let charged = match charge.as_mut() {
            Some(charge) => charge.resize(charge.bytes().saturating_add(bytes)).is_ok(),
            None => match ctx.retained_charge(bytes) {
                Ok(retained) => {
                    *charge = retained;
                    true
                }
                Err(_) => false,
            },
        };
        if charged {
            memo.insert(key, found);
        }
    }

    /// Whether the pattern calls a SERVICE.
    pub fn calls_service(&self) -> bool {
        self.calls_service
    }

    /// The same EXISTS with `v` substituted by `c` as well.
    pub fn with_bound(&self, v: VarId, c: Id) -> Self {
        let mut vars = Vec::with_capacity(self.vars.len());
        vars.extend_from_slice(&self.vars);
        let mut bound = Vec::with_capacity(self.bound.len().saturating_add(1));
        bound.extend_from_slice(&self.bound);
        bound.push((v, c));
        let pattern = match &self.pattern {
            ExistsPattern::Ordinary(pattern) => ExistsPattern::Ordinary(pattern.clone()),
            ExistsPattern::Checked(pattern) => ExistsPattern::Checked(pattern.clone()),
        };
        Self::from_pattern(
            pattern,
            self.calls_service,
            self.graph.clone(),
            vars,
            bound,
            self.initial,
            self.view_patterns.clone(),
            BackingCredit::None,
        )
    }

    pub(super) fn with_bound_checked(&self, v: VarId, c: Id) -> Result<Self> {
        match &self.pattern {
            ExistsPattern::Checked(pattern) => {
                let BackingCredit::Reservation(held) = &self._held else {
                    unreachable!("checked EXISTS must hold a reservation");
                };
                let preparation = held.preparation();
                let new_len = self
                    .bound
                    .len()
                    .checked_add(1)
                    .ok_or_else(|| preparation.exhausted())?;
                let held = Self::reserve_checked(preparation, self.vars.len(), new_len)?;
                let mut bound = Vec::with_capacity(new_len);
                for part in self.bound.chunks(1024) {
                    preparation.check()?;
                    bound.extend_from_slice(part);
                }
                bound.push((v, c));
                let mut vars = Vec::with_capacity(self.vars.len());
                for part in self.vars.chunks(1024) {
                    preparation.check()?;
                    vars.extend_from_slice(part);
                }
                Ok(Self::new_checked(
                    pattern.clone(),
                    self.graph.clone(),
                    vars,
                    bound,
                    self.initial,
                    self.view_patterns.clone(),
                    held,
                ))
            }
            ExistsPattern::Ordinary(pattern) => {
                let new_len = self.bound.len().saturating_add(1);
                let credit = match &self._held {
                    BackingCredit::Retained(held) => match held.owner() {
                        Some(ctx) => ctx
                            .retained_charge(Self::spec_bytes(self.vars.len(), new_len))?
                            .map_or(BackingCredit::None, BackingCredit::Retained),
                        None => BackingCredit::None,
                    },
                    BackingCredit::None
                    | BackingCredit::Reservation(_)
                    | BackingCredit::Lease(_) => BackingCredit::None,
                };
                let mut vars = Vec::with_capacity(self.vars.len());
                vars.extend_from_slice(&self.vars);
                let mut bound = Vec::with_capacity(new_len);
                bound.extend_from_slice(&self.bound);
                bound.push((v, c));
                Ok(Self::from_pattern(
                    ExistsPattern::Ordinary(pattern.clone()),
                    self.calls_service,
                    self.graph.clone(),
                    vars,
                    bound,
                    self.initial,
                    self.view_patterns.clone(),
                    credit,
                ))
            }
        }
    }

    /// Whether `v` is one of the request's own bindings, which a sub-select does not hide.
    pub(super) fn is_initial(&self, v: VarId) -> bool {
        self.initial().iter().any(|b| b.0 == v)
    }

    pub(super) fn initial(&self) -> &[(VarId, Id)] {
        &self.bound[..self.initial.count]
    }

    /// Whether the pattern reads one of [`Self::initial`] where [`Self::vars`] does not
    /// show it, so that a plan without the substitutions gives other answers.
    pub(super) fn hides_initial(&self) -> bool {
        self.initial.hidden
    }

    /// The value of `v` in the outer solution of `row`: its column, else the constant
    /// substituted for it (`UNDEF` if neither).
    #[inline]
    pub fn value(&self, row: &Row<'_>, v: VarId) -> Id {
        let id = row.get(v);
        if !id.is_undef() {
            return id;
        }
        self.bound
            .iter()
            .find(|b| b.0 == v)
            .map_or(Id::UNDEF, |b| b.1)
    }
}

/// The most entries the memo of one EXISTS keeps.
pub(super) const EXISTS_MEMO_ENTRIES: usize = 100_000;

/// The deepest expression evaluated on rayon's threads (see [`Expr::parallel`]): their
/// stack is 2 MiB unless the application sets another, and a debug build's evaluator
/// takes up to 30 KiB a level.
const PARALLEL_DEPTH: usize = 32;

/// Whether a call of `f` can construct a geometry through `Call::geometry`, whose
/// charge lasts until the query ends. `fn:apply` and `afn:eval` can select a
/// constructor at runtime.
#[cfg(feature = "geo")]
fn may_charge_geometry(f: &Func) -> bool {
    let iri = match f {
        Func::Ext(iri) => iri.as_str(),
        Func::Builtin(Function::Custom(iri)) => iri.as_str(),
        _ => return false,
    };
    iri.strip_prefix(FN) == Some("apply")
        || iri.strip_prefix(AFN) == Some("eval")
        || crate::geo::functions::charges_geometry_result(iri)
}

#[derive(Clone)]
pub enum Expr {
    Const(Id),
    /// constant term with its value decoded at compile time
    Lit(Id, Value),
    Var(VarId),
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Eq(Box<Expr>, Box<Expr>),
    SameTerm(Box<Expr>, Box<Expr>),
    Cmp(Box<Expr>, Box<Expr>, CmpOp),
    In(Box<Expr>, Vec<Expr>, Option<Arc<IriInSet>>),
    Arith(Box<Expr>, Box<Expr>, ArithOp),
    Neg(Box<Expr>),
    Pos(Box<Expr>),
    Bound(VarId),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Coalesce(Vec<Expr>),
    Exists(Arc<ExistsSpec>),
    Call(Func, Vec<Expr>),
}

#[derive(Clone, Copy, Debug)]
pub enum CmpOp {
    Lt,
    Le,
    Gt,
    Ge,
}
#[derive(Clone, Copy, Debug)]
pub enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
    /// Internal division of partial AVG totals. Ordinary decimal division
    /// and AVG use different rounding for a recurring quotient.
    AvgDiv,
}

#[derive(Clone, Debug)]
pub enum Func {
    Builtin(Function),
    Cast(NamedNode),
    Ext(String),
    /// The N-Triples form of a term. No query names it: it orders the rows of a view's
    /// `LIMIT` without `ORDER BY` (spec F13 §4.4).
    TermForm,
    Registered(Arc<super::extensions::ScalarDescriptor>),
}

/// Minimum list length for compiling an all-IRI constant `IN` / `NOT IN` list into a
/// pre-hashed [`IriInSet`].
pub(super) const IRI_IN_HASH_THRESHOLD: usize = 8;

/// Pre-hashed membership index for a long all-IRI constant `IN` / `NOT IN` list.
///
/// Stores the canonical [`Id`] of each constant IRI in the list so exact IRI inputs probe
/// in O(1), while non-IRI inputs and mixed or dynamic lists fall back to exact scalar
/// evaluation. Its heap backing is pre-admitted against query memory before allocation
/// and held until the last `Arc<IriInSet>` drops.
pub struct IriInSet {
    ids: IdSet<Id>,
    has_base: bool,
    has_delta: bool,
    has_local: bool,
    max_delta_iri_len: usize,
    bytes: u64,
    _charge: BackingCredit,
}

impl std::fmt::Debug for IriInSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IriInSet")
            .field("len", &self.ids.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl IriInSet {
    /// Byte size of an [`IriInSet`] holding `len` entries (`Arc` header + hash table).
    pub(super) fn estimated_bytes(len: usize) -> u64 {
        let header = (size_of::<Self>() + 2 * size_of::<usize>()) as u64;
        let table = sparkles_budget::sizes::table_bytes_for::<Id>(len) as u64;
        header.saturating_add(table)
    }

    /// Build a pre-admitted IRI probe set when `list` is long enough and contains only
    /// constant IRIs. Returns `None` if `list` is short, mixed, contains non-IRIs, or if
    /// the query memory budget cannot admit the hash table (falling back to linear scan).
    pub(super) fn try_compile(ctx: &Ctx, list: &[Expr]) -> Option<Arc<Self>> {
        if list.len() < IRI_IN_HASH_THRESHOLD || ctx.has_memory_failure() {
            return None;
        }
        if ctx.check().is_err() {
            return None;
        }
        let mut has_base = false;
        let mut has_delta = false;
        let mut has_local = false;
        for (i, e) in list.iter().enumerate() {
            if i.is_multiple_of(1024) && ctx.check().is_err() {
                return None;
            }
            match e {
                Expr::Const(id) if !id.is_undef() && ctx.kind(*id) == TermKind::Iri => {
                    match id.tag() {
                        Tag::Vocab => has_base = true,
                        Tag::Delta => has_delta = true,
                        Tag::Local => has_local = true,
                        _ => {}
                    }
                }
                _ => return None,
            }
        }
        let max_delta_iri_len = if has_delta {
            let mut max_len = 0usize;
            ctx.snap.generation.dvocab.with(|vocab| {
                for e in list {
                    if let Expr::Const(id) = e
                        && id.tag() == Tag::Delta
                        && let Some(key) = vocab.get(id.payload())
                    {
                        max_len = max_len.max(key.len().saturating_sub(1));
                    }
                }
            });
            max_len
        } else {
            0
        };
        let bytes = Self::estimated_bytes(list.len());
        let credit = if let Some(prep) = &ctx.source_preparation {
            match prep.reserve(bytes) {
                Ok(res) => BackingCredit::Reservation(res),
                Err(_) => return None,
            }
        } else {
            // Releasable ledger lease ties credit strictly to the `Arc<IriInSet>`
            // lifetime both before and after `ctx.attach_owner()`, and releases on
            // `try_reserve` failure.
            match ctx.memory_lease(bytes) {
                Ok(lease) => BackingCredit::Lease(lease),
                Err(_) => return None,
            }
        };
        let mut ids = IdSet::default();
        if ids.try_reserve(list.len()).is_err() {
            return None;
        }
        for (i, e) in list.iter().enumerate() {
            if i.is_multiple_of(1024) && ctx.check().is_err() {
                return None;
            }
            if let Expr::Const(id) = e {
                ids.insert(*id);
            }
        }
        Some(Arc::new(Self {
            ids,
            has_base,
            has_delta,
            has_local,
            max_delta_iri_len,
            bytes,
            _charge: credit,
        }))
    }

    #[inline]
    pub(super) fn contains(&self, id: Id) -> bool {
        self.ids.contains(&id)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.ids.len()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Expr {
    /// Construct an `IN` expression, compiling a pre-admitted [`IriInSet`] when `list` is
    /// a long all-IRI constant list.
    pub(super) fn in_expr(ctx: &Ctx, lhs: Box<Expr>, list: Vec<Expr>) -> Self {
        let iri_set = IriInSet::try_compile(ctx, &list);
        Expr::In(lhs, list, iri_set)
    }

    /// The constant term id, if this is a constant.
    pub fn const_id(&self) -> Option<Id> {
        match self {
            Expr::Const(id) | Expr::Lit(id, _) => Some(*id),
            _ => None,
        }
    }

    pub fn vars(&self, out: &mut Vec<VarId>) {
        match self.visit_vars(&mut |var| {
            out.push(var);
            Ok::<_, std::convert::Infallible>(())
        }) {
            Ok(()) => {}
            Err(uninhabited) => match uninhabited {},
        }
    }

    pub(super) fn visit_vars<E>(
        &self,
        out: &mut impl FnMut(VarId) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        match self {
            Expr::Const(_) | Expr::Lit(..) => {}
            Expr::Var(var) | Expr::Bound(var) => out(*var)?,
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Eq(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Cmp(a, b, _)
            | Expr::Arith(a, b, _) => {
                a.visit_vars(out)?;
                b.visit_vars(out)?;
            }
            Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => a.visit_vars(out)?,
            Expr::In(a, list, _) => {
                a.visit_vars(out)?;
                for expr in list {
                    expr.visit_vars(out)?;
                }
            }
            Expr::If(a, b, c) => {
                a.visit_vars(out)?;
                b.visit_vars(out)?;
                c.visit_vars(out)?;
            }
            Expr::Coalesce(list) | Expr::Call(_, list) => {
                for expr in list {
                    expr.visit_vars(out)?;
                }
            }
            Expr::Exists(spec) => {
                for &var in &spec.vars {
                    out(var)?;
                }
            }
        }
        Ok(())
    }

    pub fn var_set(&self) -> Vec<VarId> {
        let mut v = Vec::new();
        self.vars(&mut v);
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Split top-level conjunctions.
    pub fn conjuncts(self) -> Vec<Expr> {
        match self {
            Expr::And(a, b) => {
                let mut v = a.conjuncts();
                v.extend(b.conjuncts());
                v
            }
            e => vec![e],
        }
    }

    /// The number of top-level conjuncts, which [`Expr::conjuncts`] lists.
    pub fn conjunct_count(&self) -> usize {
        match self {
            Expr::And(a, b) => a.conjunct_count().saturating_add(b.conjunct_count()),
            _ => 1,
        }
    }

    /// Push the top-level conjuncts onto `out` in the order of [`Expr::conjuncts`],
    /// without a list of their own.
    pub fn conjuncts_into(self, out: &mut Vec<Expr>) {
        match self {
            Expr::And(a, b) => {
                a.conjuncts_into(out);
                b.conjuncts_into(out);
            }
            e => out.push(e),
        }
    }

    pub fn has_exists(&self) -> bool {
        match self {
            Expr::Exists(_) => true,
            Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) => false,
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Eq(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Cmp(a, b, _)
            | Expr::Arith(a, b, _) => a.has_exists() || b.has_exists(),
            Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => a.has_exists(),
            Expr::In(a, l, _) => a.has_exists() || l.iter().any(|e| e.has_exists()),
            Expr::If(a, b, c) => a.has_exists() || b.has_exists() || c.has_exists(),
            Expr::Coalesce(l) | Expr::Call(_, l) => l.iter().any(|e| e.has_exists()),
        }
    }

    /// The EXISTS patterns this expression evaluates, outermost first. Patterns nested
    /// inside an EXISTS pattern belong to that pattern's plan and are not listed.
    pub fn exists_specs<'a>(&'a self, out: &mut Vec<&'a Arc<ExistsSpec>>) {
        match self {
            Expr::Exists(spec) => out.push(spec),
            Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) => {}
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Eq(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Cmp(a, b, _)
            | Expr::Arith(a, b, _) => {
                a.exists_specs(out);
                b.exists_specs(out);
            }
            Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => a.exists_specs(out),
            Expr::In(a, l, _) => {
                a.exists_specs(out);
                l.iter().for_each(|e| e.exists_specs(out));
            }
            Expr::If(a, b, c) => {
                a.exists_specs(out);
                b.exists_specs(out);
                c.exists_specs(out);
            }
            Expr::Coalesce(l) | Expr::Call(_, l) => l.iter().for_each(|e| e.exists_specs(out)),
        }
    }

    /// Whether rows may evaluate this expression on rayon's threads: it holds no EXISTS
    /// (whose pattern is planned and run on the query's thread) and nests at most
    /// [`PARALLEL_DEPTH`] levels, so the evaluator's recursion fits a rayon thread's stack.
    /// Deeper expressions are evaluated on the query's thread, whose stack
    /// [`super::depth::with_stack`] sized for the whole algebra.
    pub fn parallel(&self) -> bool {
        self.within(PARALLEL_DEPTH, &|_| true)
    }

    /// Geometry constructors charge the query even if the resulting key is
    /// discarded. Worker scratch or unused reservation credit can make the
    /// constructor fail with a type error. Evaluate keys that can call them
    /// serially and admit their retained payload exactly.
    pub(super) fn parallel_order_key(&self) -> bool {
        #[cfg(feature = "geo")]
        {
            self.within(PARALLEL_DEPTH, &|f| !may_charge_geometry(f))
        }
        #[cfg(not(feature = "geo"))]
        self.parallel()
    }

    /// Whether this expression can call a geometry constructor, which keeps its
    /// serialized result charged for the rest of the query even when the caller
    /// discards the value. EXISTS patterns are not searched. Always false without the
    /// `geo` feature.
    pub(super) fn charges_geometry(&self) -> bool {
        #[cfg(feature = "geo")]
        {
            self.any_call(&may_charge_geometry)
        }
        #[cfg(not(feature = "geo"))]
        false
    }

    /// Whether `f` holds for a function that this expression calls outside EXISTS.
    #[cfg(feature = "geo")]
    fn any_call(&self, f: &impl Fn(&Func) -> bool) -> bool {
        let any = |e: &Expr| e.any_call(f);
        match self {
            Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) | Expr::Exists(_) => {
                false
            }
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Eq(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Cmp(a, b, _)
            | Expr::Arith(a, b, _) => any(a) || any(b),
            Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => any(a),
            Expr::In(a, l, _) => any(a) || l.iter().any(any),
            Expr::If(a, b, c) => any(a) || any(b) || any(c),
            Expr::Coalesce(l) => l.iter().any(any),
            Expr::Call(g, args) => f(g) || args.iter().any(any),
        }
    }

    /// Whether this expression fits within the stack depth and call restrictions
    /// for a parallel evaluation.
    fn within(&self, levels: usize, allowed: &impl Fn(&Func) -> bool) -> bool {
        if levels == 0 {
            return false;
        }
        let n = levels - 1;
        let within = |e: &Expr| e.within(n, allowed);
        match self {
            Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) => true,
            Expr::Exists(_) => false,
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Eq(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Cmp(a, b, _)
            | Expr::Arith(a, b, _) => within(a) && within(b),
            Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => within(a),
            Expr::In(a, l, _) => within(a) && l.iter().all(within),
            Expr::If(a, b, c) => within(a) && within(b) && within(c),
            Expr::Coalesce(l) => l.iter().all(within),
            Expr::Call(f, args) => allowed(f) && args.iter().all(within),
        }
    }

    pub fn display(&self, ctx: &Ctx) -> String {
        let mut text = String::new();
        self.write_description(ctx, &mut text)
            .expect("writing to String");
        text
    }

    /// Structural canonical encoding for result-cache keys: preserves every AST variant
    /// (including unary `+`, operator kinds, function variants, and length-prefixed
    /// constants) while keeping `?var` tokens in the format `cache::rename_anon` expects.
    pub(crate) fn cache_key(&self, ctx: &Ctx) -> String {
        let mut out = String::new();
        self.write_cache_key(ctx, &mut out);
        out
    }

    pub(crate) fn write_cache_key(&self, ctx: &Ctx, out: &mut String) {
        use std::fmt::Write;

        fn write_term(tag: &str, id: Id, ctx: &Ctx, out: &mut String) {
            let rendered = match ctx.plan_term(id) {
                Some(term) => term.to_string(),
                None => "UNDEF".to_string(),
            };
            let _ = write!(out, "({tag} {}:{rendered})", rendered.len());
        }

        fn write_list(tag: &str, args: &[Expr], ctx: &Ctx, out: &mut String) {
            let _ = write!(out, "({tag}");
            for a in args {
                out.push(' ');
                a.write_cache_key(ctx, out);
            }
            out.push(')');
        }

        match self {
            Expr::Const(id) => write_term("const", *id, ctx, out),
            Expr::Lit(id, _) => write_term("lit", *id, ctx, out),
            Expr::Var(var) => {
                let _ = write!(out, "(var ?{})", ctx.var_names.read()[*var as usize]);
            }
            Expr::Or(a, b) => {
                out.push_str("(or ");
                a.write_cache_key(ctx, out);
                out.push(' ');
                b.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::And(a, b) => {
                out.push_str("(and ");
                a.write_cache_key(ctx, out);
                out.push(' ');
                b.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::Eq(a, b) => {
                out.push_str("(eq ");
                a.write_cache_key(ctx, out);
                out.push(' ');
                b.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::Cmp(a, b, op) => {
                let _ = write!(out, "(cmp {op:?} ");
                a.write_cache_key(ctx, out);
                out.push(' ');
                b.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::Arith(a, b, op) => {
                let _ = write!(out, "(arith {op:?} ");
                a.write_cache_key(ctx, out);
                out.push(' ');
                b.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::Not(a) => {
                out.push_str("(not ");
                a.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::Neg(a) => {
                out.push_str("(neg ");
                a.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::Pos(a) => {
                out.push_str("(pos ");
                a.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::Bound(var) => {
                let _ = write!(out, "(bound ?{})", ctx.var_names.read()[*var as usize]);
            }
            Expr::Exists(_) => out.push_str("(exists)"),
            Expr::SameTerm(a, b) => {
                out.push_str("(sameTerm ");
                a.write_cache_key(ctx, out);
                out.push(' ');
                b.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::In(a, list, _) => {
                out.push_str("(in ");
                a.write_cache_key(ctx, out);
                out.push(' ');
                write_list("list", list, ctx, out);
                out.push(')');
            }
            Expr::If(a, b, c) => {
                out.push_str("(if ");
                a.write_cache_key(ctx, out);
                out.push(' ');
                b.write_cache_key(ctx, out);
                out.push(' ');
                c.write_cache_key(ctx, out);
                out.push(')');
            }
            Expr::Coalesce(args) => write_list("coalesce", args, ctx, out),
            Expr::Call(function, args) => {
                out.push_str("(call ");
                match function {
                    Func::Builtin(b) => {
                        let _ = write!(out, "(builtin {b:?})");
                    }
                    Func::Cast(iri) => {
                        let s = iri.as_str();
                        let _ = write!(out, "(cast {}:{s})", s.len());
                    }
                    Func::Registered(desc) => {
                        let iri = desc.iri.as_str();
                        let _ = write!(out, "(reg {}:{iri} {:?})", iri.len(), desc.volatility);
                    }
                    Func::Ext(iri) => {
                        let _ = write!(out, "(ext {}:{iri})", iri.len());
                    }
                    Func::TermForm => out.push_str("(term-form)"),
                }
                for a in args {
                    out.push(' ');
                    a.write_cache_key(ctx, out);
                }
                out.push(')');
            }
        }
    }

    /// Count the rendered bytes without allocating the description. Dictionary
    /// reconstruction and each temporary term must fit before they are decoded.
    pub(super) fn description_bytes(&self, ctx: &Ctx) -> Result<usize> {
        use std::fmt::Write;

        struct Count(usize);
        impl Write for Count {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                self.0 = self.0.saturating_add(s.len());
                Ok(())
            }
        }
        let mut text = Count(0);
        self.write_filter_description(ctx, &mut text)?;
        Ok(text.0)
    }

    /// Speculative FILTER planning owns the output string separately. Only the
    /// current term and dictionary scratch need decode credit while writing it.
    pub(super) fn filter_description(&self, ctx: &Ctx) -> Result<String> {
        let mut text = String::new();
        self.write_filter_description(ctx, &mut text)?;
        Ok(text)
    }

    fn write_filter_description(&self, ctx: &Ctx, text: &mut impl std::fmt::Write) -> Result<()> {
        let mut error = None;
        let written = self.write_description_with(ctx, text, &mut |id, text| {
            let rendered = (|| {
                ctx.check()?;
                let scratch = ctx.charge(0)?;
                let term = ctx.covered_batch_term(id, |bytes| scratch.add(bytes))?;
                Ok(match term {
                    Some(term) => write!(text, "{term}"),
                    None => text.write_str("UNDEF"),
                })
            })();
            match rendered {
                Ok(written) => written,
                Err(e) => {
                    error = Some(e);
                    Err(std::fmt::Error)
                }
            }
        });
        if let Some(error) = error {
            return Err(error);
        }
        written.expect("writing to a string or byte counter");
        Ok(())
    }

    pub(super) fn write_description<W: std::fmt::Write + ?Sized>(
        &self,
        ctx: &Ctx,
        text: &mut W,
    ) -> std::fmt::Result {
        self.write_description_with(ctx, text, &mut |id, text| match ctx.plan_term(id) {
            Some(term) => write!(text, "{term}"),
            None => text.write_str("UNDEF"),
        })
    }

    fn write_description_with<W: std::fmt::Write + ?Sized>(
        &self,
        ctx: &Ctx,
        text: &mut W,
        term: &mut impl FnMut(Id, &mut W) -> std::fmt::Result,
    ) -> std::fmt::Result {
        fn binary<W: std::fmt::Write + ?Sized>(
            ctx: &Ctx,
            text: &mut W,
            a: &Expr,
            op: &str,
            b: &Expr,
            term: &mut impl FnMut(Id, &mut W) -> std::fmt::Result,
        ) -> std::fmt::Result {
            text.write_char('(')?;
            a.write_description_with(ctx, text, term)?;
            write!(text, " {op} ")?;
            b.write_description_with(ctx, text, term)?;
            text.write_char(')')
        }
        fn arguments<W: std::fmt::Write + ?Sized>(
            ctx: &Ctx,
            text: &mut W,
            args: &[Expr],
            term: &mut impl FnMut(Id, &mut W) -> std::fmt::Result,
        ) -> std::fmt::Result {
            text.write_char('(')?;
            for (index, arg) in args.iter().enumerate() {
                if index > 0 {
                    text.write_str(", ")?;
                }
                arg.write_description_with(ctx, text, term)?;
            }
            text.write_char(')')
        }
        struct Uppercase<'a, W: ?Sized>(&'a mut W);
        impl<W: std::fmt::Write + ?Sized> std::fmt::Write for Uppercase<'_, W> {
            fn write_str(&mut self, value: &str) -> std::fmt::Result {
                for ch in value.chars().flat_map(char::to_uppercase) {
                    self.0.write_char(ch)?;
                }
                Ok(())
            }
        }

        match self {
            Expr::Const(id) | Expr::Lit(id, _) => term(*id, text),
            Expr::Var(var) => write!(text, "?{}", ctx.var_names.read()[*var as usize]),
            Expr::Or(a, b) => binary(ctx, text, a, "||", b, term),
            Expr::And(a, b) => binary(ctx, text, a, "&&", b, term),
            Expr::Eq(a, b) => binary(ctx, text, a, "=", b, term),
            Expr::Cmp(a, b, op) => binary(
                ctx,
                text,
                a,
                match op {
                    CmpOp::Lt => "<",
                    CmpOp::Le => "<=",
                    CmpOp::Gt => ">",
                    CmpOp::Ge => ">=",
                },
                b,
                term,
            ),
            Expr::Arith(a, b, op) => binary(
                ctx,
                text,
                a,
                match op {
                    ArithOp::Add => "+",
                    ArithOp::Sub => "-",
                    ArithOp::Mul => "*",
                    ArithOp::Div => "/",
                    ArithOp::AvgDiv => "AVG/",
                },
                b,
                term,
            ),
            Expr::Not(a) => {
                text.write_char('!')?;
                a.write_description_with(ctx, text, term)
            }
            Expr::Neg(a) => {
                text.write_char('-')?;
                a.write_description_with(ctx, text, term)
            }
            Expr::Pos(a) => a.write_description_with(ctx, text, term),
            Expr::Bound(var) => write!(text, "BOUND(?{})", ctx.var_names.read()[*var as usize]),
            Expr::Exists(_) => text.write_str("EXISTS{…}"),
            Expr::SameTerm(a, b) => {
                text.write_str("sameTerm")?;
                binary(ctx, text, a, ",", b, term)
            }
            Expr::In(a, list, _) => {
                a.write_description_with(ctx, text, term)?;
                text.write_str(" IN ")?;
                arguments(ctx, text, list, term)
            }
            Expr::If(a, b, c) => {
                text.write_str("IF(")?;
                a.write_description_with(ctx, text, term)?;
                text.write_str(", ")?;
                b.write_description_with(ctx, text, term)?;
                text.write_str(", ")?;
                c.write_description_with(ctx, text, term)?;
                text.write_char(')')
            }
            Expr::Coalesce(args) => {
                text.write_str("COALESCE")?;
                arguments(ctx, text, args, term)
            }
            Expr::Call(function, args) => {
                match function {
                    Func::Builtin(function) => write!(Uppercase(text), "{function:?}")?,
                    Func::Cast(iri) => write!(text, "{iri}")?,
                    Func::Registered(desc) => write!(
                        text,
                        "<{}> [scalar {:?}; {}]",
                        desc.iri.as_str(),
                        desc.volatility,
                        std::fmt::from_fn(|f| match desc.batch_rows {
                            1 => f.write_str("singleton batch"),
                            rows => write!(f, "batches of up to {rows} rows"),
                        })
                    )?,
                    Func::Ext(iri) => write!(text, "<{iri}>")?,
                    Func::TermForm => text.write_str("N-Triples form")?,
                }
                arguments(ctx, text, args, term)
            }
        }
    }
}

/// Access to the current solution.
#[repr(C, align(16))]
pub struct Row<'a> {
    // Align the slice's 16-byte stack store so it cannot cross a 64-byte cache line.
    pub map: &'a [Option<usize>],
    pub table: &'a Table,
    pub i: usize,
    /// values decoded up front for this operator, per table column and row
    pub dec: Option<&'a DecodedCols>,
    /// the answers of EXISTS patterns from their key sets, for this row's table
    pub exists: Option<&'a super::exists::Answers<'a>>,
}

/// Row-aligned decoded values for some columns of a table (`None` = not decoded).
pub type DecodedCols = Vec<Option<Vec<Option<Value>>>>;

impl Row<'_> {
    #[inline]
    pub fn get(&self, v: VarId) -> Id {
        match self.map.get(v as usize).copied().flatten() {
            Some(c) => self.table.cols[c][self.i],
            None => Id::UNDEF,
        }
    }
}

/// An evaluated expression: either an existing term id or a computed value.
#[derive(Clone, Debug)]
pub enum Val {
    Id(Id),
    V(Value),
    /// an existing term together with its already decoded value
    Dec(Id, Value),
}

impl Val {
    pub(crate) fn value(self, ctx: &Ctx) -> EvalResult<Value> {
        match self {
            Val::Id(id) => ctx.value(id).ok_or(TypeError),
            Val::V(v) | Val::Dec(_, v) => Ok(v),
        }
    }
    #[inline]
    pub fn into_id(self, ctx: &Ctx) -> Id {
        match self {
            Val::Id(id) | Val::Dec(id, _) => id,
            Val::V(v) => ctx.intern_value(&v),
        }
    }
    /// The term id, if this is an existing term (not a computed value).
    #[inline]
    fn id(&self) -> Option<Id> {
        match self {
            Val::Id(id) | Val::Dec(id, _) => Some(*id),
            Val::V(_) => None,
        }
    }
    /// The signed 64-bit value of an inline or unboxed integer, avoiding [`Ctx::value`]
    /// and [`Value`] construction on the hot integer arithmetic path.
    #[inline]
    fn inline_int(&self) -> Option<i64> {
        match self {
            Val::Id(id) | Val::Dec(id, _) if id.tag() == Tag::Int => Some(id.as_i64()),
            Val::V(Value::Integer(i)) => Some(i64::from(*i)),
            _ => None,
        }
    }
}

fn b(v: bool) -> Val {
    Val::Id(Id::from_bool(v))
}

/// A computed expression result together with the live memory charge covering its
/// allocated payload while consumers still hold it.
pub(super) struct ChargedVal<'c> {
    pub(super) val: Val,
    pub(super) charge: Option<super::ctx::Charge<'c>>,
}

impl<'c> ChargedVal<'c> {
    #[inline]
    pub(super) fn uncharged(val: Val) -> Self {
        Self { val, charge: None }
    }
}

/// A function argument value together with the live memory charge of any freshly
/// evaluated or decoded payload, released when the consumer drops the argument.
struct ChargedArg<'r, 'c> {
    val: Cow<'r, Value>,
    _charge: Option<super::ctx::Charge<'c>>,
}

impl<'r, 'c> ChargedArg<'r, 'c> {
    #[inline]
    fn into_parts(self) -> (Value, Option<super::ctx::Charge<'c>>) {
        (self.val.into_owned(), self._charge)
    }
}

impl std::ops::Deref for ChargedArg<'_, '_> {
    type Target = Value;

    #[inline]
    fn deref(&self) -> &Value {
        &self.val
    }
}

pub fn eval(e: &Expr, row: &Row<'_>, ctx: &Ctx) -> EvalResult<Val> {
    eval_charged(e, row, ctx).map(|c| c.val)
}

pub(super) fn eval_charged<'c>(
    e: &Expr,
    row: &Row<'_>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedVal<'c>> {
    match e {
        Expr::Const(id) => Ok(ChargedVal::uncharged(Val::Id(*id))),
        Expr::Lit(id, v) => Ok(ChargedVal::uncharged(Val::Dec(*id, v.clone()))),
        Expr::Var(v) => {
            let id = row.get(*v);
            if id.is_undef() {
                Err(TypeError)
            } else if let Some(dec) = row.dec
                && let Some(c) = row.map.get(*v as usize).copied().flatten()
                && let Some(Some(col)) = dec.get(c)
                && let Some(val) = &col[row.i]
            {
                Ok(ChargedVal::uncharged(Val::Dec(id, val.clone())))
            } else {
                Ok(ChargedVal::uncharged(Val::Id(id)))
            }
        }
        Expr::Bound(v) => Ok(ChargedVal::uncharged(b(!row.get(*v).is_undef()))),
        Expr::Or(a, c) => {
            let x = ebv(a, row, ctx);
            if x == Ok(true) {
                return Ok(ChargedVal::uncharged(b(true)));
            }
            if x.is_err() && (ctx.has_memory_failure() || ctx.has_extension_failure()) {
                return Err(TypeError);
            }
            let y = ebv(c, row, ctx);
            match (x, y) {
                (_, Ok(true)) => Ok(ChargedVal::uncharged(b(true))),
                (Ok(false), Ok(false)) => Ok(ChargedVal::uncharged(b(false))),
                _ => Err(TypeError),
            }
        }
        Expr::And(a, c) => {
            let x = ebv(a, row, ctx);
            if x == Ok(false) {
                return Ok(ChargedVal::uncharged(b(false)));
            }
            if x.is_err() && (ctx.has_memory_failure() || ctx.has_extension_failure()) {
                return Err(TypeError);
            }
            let y = ebv(c, row, ctx);
            match (x, y) {
                (_, Ok(false)) => Ok(ChargedVal::uncharged(b(false))),
                (Ok(true), Ok(true)) => Ok(ChargedVal::uncharged(b(true))),
                _ => Err(TypeError),
            }
        }
        Expr::Not(a) => Ok(ChargedVal::uncharged(b(!ebv(a, row, ctx)?))),
        Expr::Eq(a, c) => {
            let x = eval_charged(a, row, ctx)?;
            let y = eval_charged(c, row, ctx)?;
            Ok(ChargedVal::uncharged(b(val_eq(x.val, y.val, ctx)?)))
        }
        Expr::SameTerm(a, c) => {
            let x = eval(a, row, ctx)?.into_id(ctx);
            if ctx.has_memory_failure() {
                return Err(TypeError);
            }
            let y = eval(c, row, ctx)?.into_id(ctx);
            if ctx.has_memory_failure() {
                return Err(TypeError);
            }
            Ok(ChargedVal::uncharged(b(x == y)))
        }
        Expr::Cmp(a, c, op) => {
            let x = eval_charged(a, row, ctx)?;
            let y = eval_charged(c, row, ctx)?;
            let o = val_cmp(x.val, y.val, ctx)?;
            Ok(ChargedVal::uncharged(b(match o {
                None => false,
                Some(o) => match op {
                    CmpOp::Lt => o == Ordering::Less,
                    CmpOp::Le => o != Ordering::Greater,
                    CmpOp::Gt => o == Ordering::Greater,
                    CmpOp::Ge => o != Ordering::Less,
                },
            })))
        }
        Expr::In(a, list, iri_set) => {
            let x = eval_charged(a, row, ctx)?;
            if let Some(set) = iri_set {
                match &x.val {
                    Val::Id(id) | Val::Dec(id, _)
                        if !id.is_undef() && ctx.kind(*id) == TermKind::Iri =>
                    {
                        return Ok(ChargedVal::uncharged(b(set.contains(*id))));
                    }
                    Val::V(Value::Iri(iri)) => {
                        let need_delta = set.has_delta && iri.len() <= set.max_delta_iri_len;
                        let over_delta_probe = need_delta
                            && iri.len().saturating_add(1) > crate::vocab::PREPARED_PROBE_BYTES;
                        if over_delta_probe {
                            // Compare directly against the constant set's borrowed delta
                            // and local keys in bounded chunks: zero owned value decoding
                            // (avoiding the scalar 8x decode envelope) and zero linear
                            // delta-vocab walk.
                            for e in list {
                                if let Expr::Const(id) = e
                                    && matches!(id.tag(), Tag::Delta | Tag::Local)
                                {
                                    match ctx.iri_id_matches_checked(*id, iri) {
                                        Ok(true) => {
                                            return Ok(ChargedVal::uncharged(b(true)));
                                        }
                                        Ok(false) => {}
                                        Err(error) => {
                                            ctx.fail_memory(&error);
                                            return Err(TypeError);
                                        }
                                    }
                                }
                            }
                            if !set.has_base {
                                return Ok(ChargedVal::uncharged(b(false)));
                            }
                            match ctx.lookup_existing_iri_checked(iri, true, false, false) {
                                Ok(Some(id)) => {
                                    return Ok(ChargedVal::uncharged(b(set.contains(id))));
                                }
                                Ok(None) => return Ok(ChargedVal::uncharged(b(false))),
                                Err(crate::Error::BudgetExceeded(_)) => {
                                    // Delta and local constants were already checked
                                    // directly without matching; compare only base
                                    // constants so a refused base key copy never decodes
                                    // long delta constants into owned values.
                                    let mut base_err = false;
                                    for e in list {
                                        if let Expr::Const(id) = e
                                            && id.tag() == Tag::Vocab
                                        {
                                            match eval_charged(e, row, ctx)
                                                .and_then(|y| val_eq(x.val.clone(), y.val, ctx))
                                            {
                                                Ok(true) => {
                                                    return Ok(ChargedVal::uncharged(b(true)));
                                                }
                                                Ok(false) => {}
                                                Err(_) => {
                                                    if ctx.has_memory_failure() {
                                                        return Err(TypeError);
                                                    }
                                                    base_err = true;
                                                }
                                            }
                                        }
                                    }
                                    return if base_err {
                                        Err(TypeError)
                                    } else {
                                        Ok(ChargedVal::uncharged(b(false)))
                                    };
                                }
                                Err(error) => {
                                    ctx.fail_memory(&error);
                                    return Err(TypeError);
                                }
                            }
                        } else {
                            match ctx.lookup_existing_iri_checked(
                                iri,
                                set.has_base,
                                need_delta,
                                set.has_local,
                            ) {
                                Ok(Some(id)) => {
                                    return Ok(ChargedVal::uncharged(b(set.contains(id))));
                                }
                                Ok(None) => return Ok(ChargedVal::uncharged(b(false))),
                                Err(crate::Error::BudgetExceeded(_)) => {
                                    // Optional probe scratch was refused by the query budget;
                                    // fall through to exact scalar comparison without latching
                                    // a fatal memory failure.
                                }
                                Err(error) => {
                                    ctx.fail_memory(&error);
                                    return Err(TypeError);
                                }
                            }
                        }
                    }
                    _ => {
                        // Non-IRI input (literal, blank node, triple term, etc.):
                        // fall back to exact scalar evaluation.
                    }
                }
            }
            let mut err = false;
            for e in list {
                match eval_charged(e, row, ctx).and_then(|y| val_eq(x.val.clone(), y.val, ctx)) {
                    Ok(true) => return Ok(ChargedVal::uncharged(b(true))),
                    Ok(false) => {}
                    Err(_) => {
                        if ctx.has_memory_failure() || ctx.has_extension_failure() {
                            return Err(TypeError);
                        }
                        err = true;
                    }
                }
            }
            if err {
                Err(TypeError)
            } else {
                Ok(ChargedVal::uncharged(b(false)))
            }
        }
        Expr::Arith(a, c, op) => {
            let va = eval(a, row, ctx)?;
            if matches!(op, ArithOp::AvgDiv) {
                let x = va.value(ctx)?;
                let y = eval(c, row, ctx)?.value(ctx)?;
                let Value::Integer(n) = y else {
                    return Err(TypeError);
                };
                let rows = u64::try_from(i64::from(n)).map_err(|_| TypeError)?;
                if rows == 0 {
                    return Err(TypeError);
                }
                let mut charge = None;
                let value = match Num::of(&x)? {
                    Num::Float(_) | Num::Double(_) => arith(NumOp::Div, &x, &y)?,
                    exact => {
                        use super::value::{avg_fixed_integer, avg_fixed_raw, decimal_raw};
                        let fixed = match exact {
                            Num::Integer(i) => avg_fixed_integer(i128::from(i64::from(i)), rows),
                            Num::Decimal(d) => avg_fixed_raw(decimal_raw(d), rows),
                            _ => None,
                        };
                        if let Some(d) = fixed {
                            return Ok(ChargedVal {
                                val: Val::V(Value::Decimal(d)),
                                charge,
                            });
                        }
                        charge = Some(ctx.charge(super::bignum::AGG_SUM_SCRATCH_BYTES).map_err(
                            |e| {
                                ctx.fail_memory(&e);
                                TypeError
                            },
                        )?);
                        super::value::avg_big_decimal(&exact.to_big_dec().ok_or(TypeError)?, rows)
                            .ok_or(TypeError)?
                    }
                };
                return Ok(ChargedVal {
                    val: Val::V(value),
                    charge,
                });
            }
            if !matches!(op, ArithOp::Div)
                && let Some(ia) = va.inline_int()
            {
                drop(va);
                let vc = eval(c, row, ctx)?;
                if let Some(ic) = vc.inline_int() {
                    let r = match op {
                        ArithOp::Add => ia.checked_add(ic),
                        ArithOp::Sub => ia.checked_sub(ic),
                        ArithOp::Mul => ia.checked_mul(ic),
                        ArithOp::Div | ArithOp::AvgDiv => unreachable!(),
                    };
                    if let Some(id) = r.and_then(Id::from_i64) {
                        return Ok(ChargedVal::uncharged(Val::Id(id)));
                    }
                }
                let y = vc.value(ctx)?;
                return arith_values(op, &Value::Integer(ia.into()), &y).map(ChargedVal::uncharged);
            }
            let x = va.value(ctx)?;
            let y = eval(c, row, ctx)?.value(ctx)?;
            arith_values(op, &x, &y).map(ChargedVal::uncharged)
        }
        Expr::Neg(a) => {
            let va = eval(a, row, ctx)?;
            if let Some(i) = va.inline_int()
                && let Some(id) = i.checked_neg().and_then(Id::from_i64)
            {
                return Ok(ChargedVal::uncharged(Val::Id(id)));
            }
            let x = va.value(ctx)?;
            Ok(ChargedVal::uncharged(Val::V(match Num::of(&x)? {
                Num::Integer(i) => i.checked_neg().map(Value::Integer).unwrap_or_else(|| {
                    Value::from_bigint(super::bignum::BigInt::from_i64(i64::from(i)).negated())
                }),
                Num::BigInteger(i) => Value::from_bigint(i.negated()),
                Num::Decimal(d) => d.checked_neg().map(Value::Decimal).unwrap_or_else(|| {
                    Value::from_bigdec(super::bignum::BigDec::from_oxs_decimal(d).negated())
                }),
                Num::BigDecimal(d) => Value::from_bigdec(d.negated()),
                Num::Float(f) => Value::Float(-f),
                Num::Double(d) => Value::Double(-d),
            })))
        }
        Expr::Pos(a) => {
            let x = eval(a, row, ctx)?.value(ctx)?;
            Num::of(&x)?;
            Ok(ChargedVal::uncharged(Val::V(x)))
        }
        Expr::If(c, t, f) => {
            if ebv(c, row, ctx)? {
                eval_charged(t, row, ctx)
            } else {
                eval_charged(f, row, ctx)
            }
        }
        Expr::Coalesce(l) => {
            for e in l {
                match eval_charged(e, row, ctx) {
                    Ok(v) => return Ok(v),
                    Err(_) if ctx.has_memory_failure() || ctx.has_extension_failure() => {
                        return Err(TypeError);
                    }
                    Err(_) => {}
                }
            }
            Err(TypeError)
        }
        Expr::Exists(spec) => {
            if let Some(found) = row.exists.and_then(|a| a.get(spec, row.table, row.i)) {
                return Ok(ChargedVal::uncharged(b(found)));
            }
            let key: Vec<Id> = spec.vars.iter().map(|&v| spec.value(row, v)).collect();
            // nothing to substitute: one answer for every such row
            let unbound = !ctx.calls_extensions && key.iter().all(|id| id.is_undef());
            if unbound && let Some(&r) = spec.unbound.get() {
                return Ok(ChargedVal::uncharged(b(r)));
            }
            if !ctx.calls_extensions
                && let Some(&r) = spec.memo.lock().get(&key)
            {
                return Ok(ChargedVal::uncharged(b(r)));
            }
            let r = super::exists::per_row(|| {
                spec.decor.work.substitution();
                super::plan::eval_exists(ctx, spec, &key, &row.table.vars)
            })
            .map_err(|error| {
                // Preserve fatal refusals when an outer expression handles TypeError;
                // callback-originated failures already record `ctx.fail_extension` at
                // their callback failure site, so ordinary resource refusals must not
                // fan out to sibling writers sharing the dataset UUID.
                ctx.fail_memory(&error);
                TypeError
            })?;
            if unbound {
                let _ = spec.unbound.set(r);
            } else if !ctx.calls_extensions {
                spec.remember(ctx, key, r);
            }
            Ok(ChargedVal::uncharged(b(r)))
        }
        Expr::Call(f, args) => call_charged(f, args, row, ctx),
    }
}

/// Does evaluating `e` require decoded values (as opposed to only ids / term kinds)?
pub fn needs_values(e: &Expr) -> bool {
    let simple = |x: &Expr| matches!(x, Expr::Var(_) | Expr::Const(_) | Expr::Lit(..));
    match e {
        Expr::Const(_) | Expr::Lit(..) | Expr::Bound(_) => false,
        Expr::SameTerm(a, b) => !(simple(a) && simple(b)),
        Expr::Not(a) => needs_values(a),
        Expr::And(a, b) | Expr::Or(a, b) => needs_values(a) || needs_values(b),
        Expr::Call(
            Func::Builtin(Function::IsIri | Function::IsBlank | Function::IsLiteral),
            args,
        ) => !args.iter().all(simple),
        _ => true,
    }
}

/// Whether a predicate can compare its operands without reading their lexical
/// values. Literal equality still needs SPARQL promotion and error semantics.
pub(super) fn id_predicate(e: &Expr, ctx: &Ctx) -> bool {
    let simple = |x: &Expr| matches!(x, Expr::Var(_) | Expr::Const(_) | Expr::Lit(..));
    let atomic = |x: &Expr| {
        x.const_id()
            .is_some_and(|id| matches!(ctx.kind(id), TermKind::Iri | TermKind::BNode))
    };
    match e {
        Expr::Const(_) | Expr::Lit(..) | Expr::Bound(_) | Expr::Exists(_) => true,
        Expr::SameTerm(a, b) => simple(a) && simple(b),
        Expr::Eq(a, b) => (atomic(a) && simple(b)) || (simple(a) && atomic(b)),
        Expr::In(a, l, _) => simple(a) && l.iter().all(atomic),
        Expr::Call(
            Func::Builtin(Function::IsIri | Function::IsBlank | Function::IsLiteral),
            args,
        ) => args.iter().all(simple),
        _ => false,
    }
}

/// The variables of `e` whose decoded values its evaluation reads. A variable compared
/// with a constant IRI or blank node, by `=`, `!=` or `IN`, is answered from term ids and
/// kinds, and so is one under `sameTerm`, `isIRI`, `isBlank`, `isLiteral` or `BOUND`. An
/// EXISTS pattern takes its variables' ids. A variable elsewhere is listed, and so is a
/// bare variable, whose decoded value some callers sort or hash on. Leaving a variable
/// out never changes an answer, since its rows then read their values one at a time.
pub fn value_vars(e: &Expr, ctx: &Ctx, out: &mut Vec<VarId>) {
    if id_predicate(e, ctx) {
        return;
    }
    match e {
        Expr::Not(a) => value_vars(a, ctx, out),
        Expr::And(a, b) | Expr::Or(a, b) => {
            value_vars(a, ctx, out);
            value_vars(b, ctx, out);
        }
        Expr::If(a, b, c) => {
            value_vars(a, ctx, out);
            value_vars(b, ctx, out);
            value_vars(c, ctx, out);
        }
        Expr::Coalesce(l) => l.iter().for_each(|x| value_vars(x, ctx, out)),
        _ => e.vars(out),
    }
}

pub fn ebv(e: &Expr, row: &Row<'_>, ctx: &Ctx) -> EvalResult<bool> {
    match eval(e, row, ctx)? {
        Val::Id(id) if id.tag() == crate::id::Tag::Bool => Ok(id.as_bool()),
        v => v.value(ctx)?.ebv(),
    }
}

/// Whether `id` is the `NaN` of `xsd:double` or `xsd:float`, the only term that `=` does
/// not find equal to itself.
pub(super) fn is_nan(id: Id, ctx: &Ctx) -> Result<bool> {
    use crate::id::Tag;
    use crate::vocab::numeric::Numeric;
    match id.tag() {
        Tag::Double => return Ok(id.as_f64().is_nan()),
        Tag::Vocab | Tag::Delta | Tag::Local if ctx.kind(id) == TermKind::Literal => {}
        _ => return Ok(false),
    }
    let vocab = &ctx.snap.generation.vocab;
    if id.tag() == Tag::Vocab
        && let Some(column) = vocab.numeric()
    {
        match column.get(vocab.rank_or_end(id).0) {
            Numeric::Unknown => {}
            Numeric::Float(f) => return Ok(f.is_nan()),
            Numeric::Double(d) => return Ok(d.is_nan()),
            _ => return Ok(false),
        }
    }
    let nan = ctx.with_controlled_key(id, |key| {
        Ok(key
            .strip_prefix(b"\"NaN")
            .and_then(|k| k.strip_prefix(&[crate::id::KEY_SEP, b'^']))
            .is_some_and(|dt| {
                dt == xsd::DOUBLE.as_str().as_bytes() || dt == xsd::FLOAT.as_str().as_bytes()
            }))
    })?;
    Ok(nan.unwrap_or(false))
}

fn val_eq(x: Val, y: Val, ctx: &Ctx) -> EvalResult<bool> {
    if let (Some(a), Some(c)) = (x.id(), y.id()) {
        if a == c {
            return match is_nan(a, ctx) {
                Ok(nan) => Ok(!nan),
                Err(error) => {
                    ctx.fail_memory(&error);
                    Err(TypeError)
                }
            };
        }
        // IRIs / bnodes with different ids are different terms
        let (ka, kc) = (ctx.kind(a), ctx.kind(c));
        let atomic = |k| matches!(k, TermKind::Iri | TermKind::BNode);
        if atomic(ka) || atomic(kc) || ka != kc {
            return Ok(false);
        }
    }
    equals(&x.value(ctx)?, &y.value(ctx)?)
}

fn val_cmp(x: Val, y: Val, ctx: &Ctx) -> EvalResult<Option<Ordering>> {
    if let (Some(a), Some(c)) = (x.id(), y.id()) {
        use crate::id::Tag;
        match (a.tag(), c.tag()) {
            (Tag::Int, Tag::Int) => return Ok(Some(a.as_i64().cmp(&c.as_i64()))),
            (Tag::Double, Tag::Double) => return Ok(a.as_f64().partial_cmp(&c.as_f64())),
            // two stored strings compare on their vocabulary keys, unless a column
            // already holds their decoded values
            (Tag::Vocab, Tag::Vocab) if matches!((&x, &y), (Val::Id(_), Val::Id(_))) => {
                if let Some(o) = ctx.simple_literal_cmp(a, c) {
                    return Ok(Some(o));
                }
                if ctx.has_memory_failure() {
                    return Err(TypeError);
                }
            }
            _ => {}
        }
    }
    let (x, y) = (x.value(ctx)?, y.value(ctx)?);
    match compare(&x, &y) {
        // the lists of the Cypher view, whose elements need the request's memory
        Err(TypeError) => super::cypher::compare_lists(ctx, &x, &y),
        order => order,
    }
}

// ------------------------------------------------------------------------------
// function library
// ------------------------------------------------------------------------------

fn s(v: impl Into<Arc<str>>) -> Val {
    Val::V(Value::Str(v.into()))
}

type OwnedStringLang = Option<(Arc<str>, Option<oxrdf::BaseDirection>)>;

/// Extract string lexical text together with a zero-allocation `Arc<str>` clone of any
/// language tag (and RDF 1.2 base direction).
fn string_lang_arc(v: &Value) -> EvalResult<(&str, OwnedStringLang)> {
    match v {
        Value::Str(s) => Ok((s.as_ref(), None)),
        Value::Lang(s, l) => Ok((s.as_ref(), Some((l.clone(), None)))),
        Value::LangDir(s, l, d) => Ok((s.as_ref(), Some((l.clone(), Some(*d))))),
        _ => Err(TypeError),
    }
}

fn lang_tag_bytes(lang: &OwnedStringLang) -> u64 {
    match lang {
        Some((l, _)) if !l.is_empty() => (l.len() as u64).saturating_add(16),
        _ => 0,
    }
}

/// Reconcile `scratch` to retain `lex_arc_bytes + tag_bytes` after converting the lexical
/// output into an `Arc<str>`, transferring already-admitted credit from `in_charge`
/// before the input drops so reused language tags are neither uncovered nor double-charged.
fn retain_string_charge<'c>(
    ctx: &'c Ctx,
    scratch: Option<super::ctx::Charge<'c>>,
    lex_arc_bytes: u64,
    tag_bytes: u64,
    in_charge: &mut Option<super::ctx::Charge<'c>>,
) -> EvalResult<Option<super::ctx::Charge<'c>>> {
    let retained = lex_arc_bytes.saturating_add(tag_bytes);
    if retained == 0 {
        return Ok(None);
    }
    let charge = match scratch {
        Some(c) => c,
        None => ctx.charge(0).map_err(|error| {
            ctx.fail_memory(&error);
            TypeError
        })?,
    };
    charge.resize_with(retained, in_charge).map_err(|error| {
        ctx.fail_memory(&error);
        TypeError
    })?;
    Ok(Some(charge))
}

/// Result string reusing an owned language tag `Arc<str>` without re-allocating the tag.
fn same_kind_arc(lang: OwnedStringLang, v: impl Into<Arc<str>>) -> Val {
    match lang {
        Some((l, Some(d))) => Val::V(Value::LangDir(v.into(), l, d)),
        Some((l, None)) => Val::V(Value::Lang(v.into(), l)),
        None => s(v),
    }
}

/// Evaluate a function argument to a value, borrowing constants and pre-decoded columns
/// instead of cloning them (cloning a shared `Arc` from every thread contends on its
/// reference count).
#[cfg(feature = "geo")]
pub(crate) fn arg<'r>(
    args: &'r [Expr],
    i: usize,
    row: &'r Row<'_>,
    ctx: &Ctx,
) -> EvalResult<Cow<'r, Value>> {
    arg_charged(args, i, row, ctx).map(|a| a.val)
}

/// Evaluate a function argument while keeping any freshly computed or decoded payload
/// charged against `ctx` until the caller drops the returned guard.
fn arg_charged<'r, 'c>(
    args: &'r [Expr],
    i: usize,
    row: &'r Row<'_>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedArg<'r, 'c>> {
    let e = args.get(i).ok_or(TypeError)?;
    match e {
        Expr::Lit(_, v) => Ok(ChargedArg {
            val: Cow::Borrowed(v),
            _charge: None,
        }),
        Expr::Var(var) => {
            if let Some(dec) = row.dec
                && let Some(c) = row.map.get(*var as usize).copied().flatten()
                && let Some(Some(col)) = dec.get(c)
                && let Some(val) = &col[row.i]
            {
                return Ok(ChargedArg {
                    val: Cow::Borrowed(val),
                    _charge: None,
                });
            }
            let id = row.get(*var);
            if id.is_undef() {
                return Err(TypeError);
            }
            decode_charged_id(ctx, id)
        }
        _ => {
            let ChargedVal { val, charge } = eval_charged(e, row, ctx)?;
            match val {
                Val::V(v) | Val::Dec(_, v) => Ok(ChargedArg {
                    val: Cow::Owned(v),
                    _charge: charge,
                }),
                Val::Id(id) => decode_charged_id(ctx, id),
            }
        }
    }
}

fn decode_charged_id<'r, 'c>(ctx: &'c Ctx, id: Id) -> EvalResult<ChargedArg<'r, 'c>> {
    let charge = ctx.charge(0).map_err(|error| {
        ctx.fail_memory(&error);
        TypeError
    })?;
    let val = ctx
        .value_checked_into(id, &charge)
        .map_err(|error| {
            ctx.fail_memory(&error);
            TypeError
        })?
        .ok_or(TypeError)?;
    let _charge = (charge.bytes() > 0).then_some(charge);
    Ok(ChargedArg {
        val: Cow::Owned(val),
        _charge,
    })
}

/// SPARQL 17.4.3.1.2 argument compatibility, including RDF 1.2 base direction.
pub(crate) fn compatible(a: super::value::StringLang<'_>, b: super::value::StringLang<'_>) -> bool {
    match (a, b) {
        (_, None) => true,
        (Some((lx, dx)), Some((ly, dy))) => lx.eq_ignore_ascii_case(ly) && dx == dy,
        (None, Some(_)) => false,
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Translate an XPath pattern and SPARQL `REGEX` / `REPLACE` flags into a Rust `regex`
/// pattern string. Returns `None` if `flags` contains an unsupported flag.
pub fn translate_xpath_pattern(pattern: &str, flags: &str) -> Option<String> {
    super::query_regex::translate_xpath_pattern(pattern, flags)
}

/// Compile an XPath pattern with SPARQL `REGEX` flags into a `regex::Regex`, for
/// callers outside query evaluation, such as ShEx shapes, which compile each pattern
/// once. Query evaluation uses the query's own programs instead.
pub fn compile_regex(pattern: &str, flags: &str) -> EvalResult<regex::Regex> {
    let b = translate_xpath_pattern(pattern, flags).ok_or(TypeError)?;
    regex::RegexBuilder::new(&b)
        .size_limit(1 << 22)
        .build()
        .map_err(|_| TypeError)
}

/// XPath replacement string → Rust regex replacement.
fn xpath_replacement(r: &str) -> EvalResult<String> {
    let mut out = String::new();
    let mut chars = r.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('\\') => out.push('\\'),
                Some('$') => out.push_str("$$"),
                _ => return Err(TypeError),
            },
            '$' => {
                let mut n = String::new();
                while let Some(d) = chars.peek().filter(|d| d.is_ascii_digit()) {
                    n.push(*d);
                    chars.next();
                }
                if n.is_empty() {
                    return Err(TypeError);
                }
                let _ = write!(out, "${{{n}}}");
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

/// SPARQL `langMatches` (RFC 4647 basic filtering): `range` is `*`, the tag itself, or
/// a prefix of it ending at a `-`, compared case-insensitively.
pub fn lang_matches(tag: &str, range: &str) -> bool {
    lang_matches_bytes(tag.as_bytes(), range.as_bytes())
}

pub(super) fn lang_matches_bytes(t: &[u8], r: &[u8]) -> bool {
    if r == b"*" {
        return !t.is_empty();
    }
    t.len() >= r.len()
        && t[..r.len()].eq_ignore_ascii_case(r)
        && (t.len() == r.len() || t[r.len()] == b'-')
}

fn round_half_up_double(d: f64) -> f64 {
    (d + 0.5).floor()
}

/// `x + y` as the SPARQL operator evaluates it, for `spk:cypherAdd`.
pub(super) fn add_values(x: &Value, y: &Value) -> EvalResult<Val> {
    arith_values(&ArithOp::Add, x, y)
}

fn arith_values(op: &ArithOp, x: &Value, y: &Value) -> EvalResult<Val> {
    let op = match op {
        ArithOp::Add => NumOp::Add,
        ArithOp::Sub => NumOp::Sub,
        ArithOp::Mul => NumOp::Mul,
        ArithOp::Div => NumOp::Div,
        ArithOp::AvgDiv => unreachable!("AVG division is evaluated with charged scratch"),
    };
    // date/time arithmetic
    match (x, y, &op) {
        (Value::DateTime(d), Value::DateTime(e), NumOp::Sub) => {
            return d
                .checked_sub(*e)
                .map(|r| Val::V(Value::DayTime(r)))
                .ok_or(TypeError);
        }
        (Value::DateTime(d), Value::DayTime(e), NumOp::Add) => {
            return d
                .checked_add_day_time_duration(*e)
                .map(|r| Val::V(Value::DateTime(r)))
                .ok_or(TypeError);
        }
        (Value::DateTime(d), Value::DayTime(e), NumOp::Sub) => {
            return d
                .checked_sub_day_time_duration(*e)
                .map(|r| Val::V(Value::DateTime(r)))
                .ok_or(TypeError);
        }
        (Value::DateTime(d), Value::YearMonth(e), NumOp::Add) => {
            return d
                .checked_add_year_month_duration(*e)
                .map(|r| Val::V(Value::DateTime(r)))
                .ok_or(TypeError);
        }
        (Value::DateTime(d), Value::YearMonth(e), NumOp::Sub) => {
            return d
                .checked_sub_year_month_duration(*e)
                .map(|r| Val::V(Value::DateTime(r)))
                .ok_or(TypeError);
        }
        (Value::DateTime(d), Value::Duration(e), NumOp::Add) => {
            return d
                .checked_add_duration(*e)
                .map(|r| Val::V(Value::DateTime(r)))
                .ok_or(TypeError);
        }
        (Value::DateTime(d), Value::Duration(e), NumOp::Sub) => {
            return d
                .checked_sub_duration(*e)
                .map(|r| Val::V(Value::DateTime(r)))
                .ok_or(TypeError);
        }
        (Value::Date(d), Value::Date(e), NumOp::Sub) => {
            return d
                .checked_sub(*e)
                .map(|r| Val::V(Value::DayTime(r)))
                .ok_or(TypeError);
        }
        (Value::DayTime(d), Value::DayTime(e), NumOp::Add) => {
            return d
                .checked_add(*e)
                .map(|r| Val::V(Value::DayTime(r)))
                .ok_or(TypeError);
        }
        (Value::DayTime(d), Value::DayTime(e), NumOp::Sub) => {
            return d
                .checked_sub(*e)
                .map(|r| Val::V(Value::DayTime(r)))
                .ok_or(TypeError);
        }
        (Value::YearMonth(d), Value::YearMonth(e), NumOp::Add) => {
            return d
                .checked_add(*e)
                .map(|r| Val::V(Value::YearMonth(r)))
                .ok_or(TypeError);
        }
        (Value::YearMonth(d), Value::YearMonth(e), NumOp::Sub) => {
            return d
                .checked_sub(*e)
                .map(|r| Val::V(Value::YearMonth(r)))
                .ok_or(TypeError);
        }
        // ARQ's and F&O's other operators on dates, times and durations
        _ => {
            if let Some(r) = fnlib::temporal(x, y, &op) {
                return r.map(Val::V);
            }
        }
    }
    arith(op, x, y).map(Val::V)
}

fn call_charged<'c>(
    f: &Func,
    args: &[Expr],
    row: &Row<'_>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedVal<'c>> {
    match f {
        Func::Builtin(Function::Abs) if args.len() == 1 => {
            let va = eval(&args[0], row, ctx)?;
            if let Some(i) = va.inline_int()
                && let Some(id) = i.checked_abs().and_then(Id::from_i64)
            {
                return Ok(ChargedVal::uncharged(Val::Id(id)));
            }
            builtin_abs(&va.value(ctx)?).map(ChargedVal::uncharged)
        }
        Func::Builtin(f) => builtin_charged(f, args, row, ctx),
        Func::Cast(dt) => cast_charged(dt, arg_charged(args, 0, row, ctx)?, ctx),
        Func::Ext(iri) => extension_charged(iri, args, row, ctx),
        Func::TermForm => term_form(args, row, ctx),
        Func::Registered(descriptor) => {
            registered(descriptor, args, row, ctx).map(ChargedVal::uncharged)
        }
    }
}

/// The N-Triples form of the term of the only argument, charged before it is written.
fn term_form<'c>(args: &[Expr], row: &Row<'_>, ctx: &'c Ctx) -> EvalResult<ChargedVal<'c>> {
    use std::fmt::Write;
    struct Count(u64);
    impl Write for Count {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 = self.0.saturating_add(s.len() as u64);
            Ok(())
        }
    }
    let id = eval(args.first().ok_or(TypeError)?, row, ctx)?.into_id(ctx);
    let term = ctx.term(id).ok_or(TypeError)?;
    let mut bytes = Count(0);
    write!(bytes, "{term}").map_err(|_| TypeError)?;
    // the string and the shared copy the value keeps
    let charge = ctx
        .charge(bytes.0.saturating_mul(2).saturating_add(16))
        .map_err(|error| {
            ctx.fail_memory(&error);
            TypeError
        })?;
    Ok(ChargedVal {
        val: Val::V(Value::Str(term.to_string().into())),
        charge: Some(charge),
    })
}

fn builtin_abs(v: &Value) -> EvalResult<Val> {
    Ok(Val::V(match Num::of(v)? {
        Num::Integer(i) => i.checked_abs().map(Value::Integer).unwrap_or_else(|| {
            Value::from_bigint(super::bignum::BigInt::from_i64(i64::from(i)).abs())
        }),
        Num::BigInteger(i) => Value::from_bigint(i.abs()),
        Num::Decimal(d) => d.checked_abs().map(Value::Decimal).unwrap_or_else(|| {
            Value::from_bigdec(super::bignum::BigDec::from_oxs_decimal(d).abs())
        }),
        Num::BigDecimal(d) => Value::from_bigdec(d.abs()),
        Num::Float(f) => Value::Float(f.abs()),
        Num::Double(d) => Value::Double(d.abs()),
    }))
}

fn registered(
    descriptor: &super::extensions::ScalarDescriptor,
    args: &[Expr],
    row: &Row<'_>,
    ctx: &Ctx,
) -> EvalResult<Val> {
    use super::registeredcall::{Refused, arguments, call, result_id};
    if !descriptor.arity.contains(&args.len()) {
        return Err(TypeError);
    }
    let fail = |refused: Refused| {
        if let Refused::Fatal(error) = refused {
            ctx.fail_extension(error);
        }
        TypeError
    };
    ctx.check().map_err(|e| fail(e.into()))?;
    let input = arguments(args, row, ctx).map_err(fail)?;
    let rows = [input.terms];
    let result = call(descriptor, ctx, &rows).map_err(fail)?.pop();
    let term = result
        .expect("one result per row")
        .map_err(|error| fail(Refused::Fatal(error)))?;
    let bytes = super::extensions::term_bytes(&term).map_err(|error| fail(error.into()))?;
    let _output = ctx.charge(bytes).map_err(|e| fail(e.into()))?;
    let id = result_id(ctx, &term, &rows[0]).map_err(fail)?;
    Ok(Val::Id(id))
}

fn builtin_charged<'c>(
    f: &Function,
    args: &[Expr],
    row: &Row<'_>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedVal<'c>> {
    use Function as F;
    let a0 = || arg_charged(args, 0, row, ctx);
    let a1 = || arg_charged(args, 1, row, ctx);
    let a2 = || arg_charged(args, 2, row, ctx);
    let id0 = || -> EvalResult<Id> {
        let id = eval(args.first().ok_or(TypeError)?, row, ctx)?.into_id(ctx);
        if ctx.has_memory_failure() {
            return Err(TypeError);
        }
        Ok(id)
    };
    Ok(ChargedVal::uncharged(match f {
        F::Str => {
            let v = eval_charged(args.first().ok_or(TypeError)?, row, ctx)?;
            if let Some(id) = v.val.id() {
                let charge = ctx.charge(0).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?;
                if let Some(Term::Literal(l)) =
                    ctx.term_checked_into(id, &charge).map_err(|error| {
                        ctx.fail_memory(&error);
                        TypeError
                    })?
                {
                    let lex = l.value();
                    let arc_bytes = if lex.is_empty() {
                        0
                    } else {
                        (lex.len() as u64).saturating_add(16)
                    };
                    if arc_bytes > 0 {
                        charge
                            .cover((lex.len() as u64).saturating_add(arc_bytes), 0)
                            .map_err(|error| {
                                ctx.fail_memory(&error);
                                TypeError
                            })?;
                    }
                    let val = s(lex);
                    drop(l);
                    let _ = charge.resize(arc_bytes);
                    return Ok(ChargedVal {
                        val,
                        charge: (arc_bytes > 0).then_some(charge),
                    });
                }
            }
            let ChargedVal { val, charge } = v;
            let lex = val.value(ctx)?.lexical()?;
            return Ok(ChargedVal {
                val: s(lex),
                charge,
            });
        }
        F::Lang => {
            let (v, charge) = a0()?.into_parts();
            match v {
                Value::Lang(_, l) | Value::LangDir(_, l, _) => {
                    let arc_bytes = if l.is_empty() {
                        0
                    } else {
                        (l.len() as u64).saturating_add(16)
                    };
                    let charge = if arc_bytes > 0 {
                        match charge {
                            Some(c) => {
                                c.resize(arc_bytes).map_err(|error| {
                                    ctx.fail_memory(&error);
                                    TypeError
                                })?;
                                Some(c)
                            }
                            None => None,
                        }
                    } else {
                        drop(charge);
                        None
                    };
                    return Ok(ChargedVal { val: s(l), charge });
                }
                v if v.is_literal() => s(""),
                _ => return Err(TypeError),
            }
        }
        F::LangMatches => {
            let t = a0()?;
            let r = a1()?;
            b(lang_matches(
                t.as_str().ok_or(TypeError)?,
                r.as_str().ok_or(TypeError)?,
            ))
        }
        F::Datatype => {
            let v = eval(&args[0], row, ctx)?;
            let dt = match &v {
                Val::Id(id) | Val::Dec(id, _) => match ctx.term(*id) {
                    Some(Term::Literal(l)) => l.datatype().into_owned(),
                    _ => return Err(TypeError),
                },
                Val::V(v) => v.datatype()?,
            };
            Val::V(Value::Iri(dt.as_str().into()))
        }
        F::Iri => {
            let (v, charge) = a0()?.into_parts();
            match v {
                Value::Iri(i) => {
                    return Ok(ChargedVal {
                        val: Val::V(Value::Iri(i)),
                        charge,
                    });
                }
                Value::Str(st) => {
                    if let Some(base) = &ctx.base_iri {
                        let est = (base.as_str().len() as u64)
                            .saturating_add(st.len() as u64)
                            .saturating_add(16);
                        let scratch = ctx
                            .charge(est.saturating_mul(2).saturating_add(16))
                            .map_err(|error| {
                                ctx.fail_memory(&error);
                                TypeError
                            })?;
                        let iri = base.resolve(&st).map_err(|_| TypeError)?.into_inner();
                        let arc_bytes = if iri.is_empty() {
                            0
                        } else {
                            (iri.len() as u64).saturating_add(16)
                        };
                        let peak = (iri.capacity() as u64).saturating_add(arc_bytes);
                        scratch.cover(peak, 0).map_err(|error| {
                            ctx.fail_memory(&error);
                            TypeError
                        })?;
                        let arc: Arc<str> = iri.into();
                        drop(st);
                        drop(charge);
                        let _ = scratch.resize(arc_bytes);
                        return Ok(ChargedVal {
                            val: Val::V(Value::Iri(arc)),
                            charge: (arc_bytes > 0).then_some(scratch),
                        });
                    }
                    oxiri::Iri::parse(&*st).map_err(|_| TypeError)?;
                    return Ok(ChargedVal {
                        val: Val::V(Value::Iri(st)),
                        charge,
                    });
                }
                _ => return Err(TypeError),
            }
        }
        F::BNode => {
            if args.is_empty() {
                Val::Id(ctx.fresh_bnode())
            } else {
                let st = a0()?;
                let st = st.as_str().ok_or(TypeError)?;
                // same string → same blank node within one solution
                // key: the solution's bindings, ignoring blank nodes minted by this query
                let key: Vec<Id> = row
                    .table
                    .cols
                    .iter()
                    .map(|c| c[row.i])
                    .filter(|id| {
                        !(id.tag() == crate::id::Tag::BNode
                            && id.payload() & Id::LOCAL_BNODE_BIT != 0)
                    })
                    .collect();
                let id = ctx.bnode_for_row(key, st);
                if ctx.has_memory_failure() {
                    return Err(TypeError);
                }
                Val::Id(id)
            }
        }
        F::Rand => Val::V(Value::Double(rand::random::<f64>().into())),
        F::Abs => builtin_abs(&*a0()?)?,
        F::Ceil => Val::V(match Num::of(&*a0()?)? {
            Num::Integer(i) => Value::Integer(i),
            Num::BigInteger(i) => Value::from_bigint(i.clone()),
            Num::Decimal(d) => match d.checked_ceil() {
                Some(v) => Value::Decimal(v),
                None => Value::from_bigdec(
                    super::bignum::BigDec::from_oxs_decimal(d)
                        .ceil()
                        .ok_or(TypeError)?,
                ),
            },
            Num::BigDecimal(d) => Value::from_bigdec(d.ceil().ok_or(TypeError)?),
            Num::Float(f) => Value::Float(f.ceil()),
            Num::Double(d) => Value::Double(d.ceil()),
        }),
        F::Floor => Val::V(match Num::of(&*a0()?)? {
            Num::Integer(i) => Value::Integer(i),
            Num::BigInteger(i) => Value::from_bigint(i.clone()),
            Num::Decimal(d) => match d.checked_floor() {
                Some(v) => Value::Decimal(v),
                None => Value::from_bigdec(
                    super::bignum::BigDec::from_oxs_decimal(d)
                        .floor()
                        .ok_or(TypeError)?,
                ),
            },
            Num::BigDecimal(d) => Value::from_bigdec(d.floor().ok_or(TypeError)?),
            Num::Float(f) => Value::Float(f.floor()),
            Num::Double(d) => Value::Double(d.floor()),
        }),
        F::Round => Val::V(match Num::of(&*a0()?)? {
            Num::Integer(i) => Value::Integer(i),
            Num::BigInteger(i) => Value::from_bigint(i.clone()),
            Num::Decimal(d) => match d.checked_round() {
                Some(v) => Value::Decimal(v),
                None => Value::from_bigdec(
                    super::bignum::BigDec::from_oxs_decimal(d)
                        .round()
                        .ok_or(TypeError)?,
                ),
            },
            Num::BigDecimal(d) => Value::from_bigdec(d.round().ok_or(TypeError)?),
            Num::Float(f) => Value::Float((round_half_up_double(f64::from(f)) as f32).into()),
            Num::Double(d) => Value::Double(round_half_up_double(d.into()).into()),
        }),
        F::Concat => {
            // Stream arguments one at a time so evaluated inputs are never buffered in
            // parallel, admit every growth reallocation and the `String` + `Arc<str>`
            // conversion overlap up front, reuse any common language tag `Arc<str>`
            // without copying it, and keep both lexical and tag bytes charged.
            let mut out = String::new();
            let scratch = ctx.charge(0).map_err(|error| {
                ctx.fail_memory(&error);
                TypeError
            })?;
            let mut tag: Option<OwnedStringLang> = None;
            let mut tag_charge: Option<super::ctx::Charge<'c>> = None;
            for i in 0..args.len() {
                let mut v = arg_charged(args, i, row, ctx)?;
                let (st, ld) = string_lang_arc(&v)?;
                let next_len = out.len().saturating_add(st.len());
                if next_len > out.capacity() {
                    let next_cap = next_len.max(out.capacity().saturating_mul(2));
                    let realloc_peak = if out.capacity() > 0 {
                        (out.capacity() as u64).saturating_add(next_cap as u64)
                    } else {
                        next_cap as u64
                    };
                    scratch.cover(realloc_peak, 0).map_err(|error| {
                        ctx.fail_memory(&error);
                        TypeError
                    })?;
                    out.reserve_exact(next_cap - out.len());
                    let _ = scratch.resize(out.capacity() as u64);
                }
                out.push_str(st);
                tag = match tag {
                    None => {
                        let tb = lang_tag_bytes(&ld);
                        if tb > 0 {
                            let tc = ctx.charge(0).map_err(|error| {
                                ctx.fail_memory(&error);
                                TypeError
                            })?;
                            tc.resize_with(tb, &mut v._charge).map_err(|error| {
                                ctx.fail_memory(&error);
                                TypeError
                            })?;
                            tag_charge = Some(tc);
                        }
                        Some(ld)
                    }
                    Some(prev) if prev == ld => Some(prev),
                    Some(_) => {
                        tag_charge = None;
                        Some(None)
                    }
                };
            }
            let final_tag = tag.flatten();
            let tag_bytes = lang_tag_bytes(&final_tag);
            let arc_bytes = if out.is_empty() {
                0
            } else {
                (out.len() as u64).saturating_add(16)
            };
            if arc_bytes > 0 {
                scratch
                    .cover((out.capacity() as u64).saturating_add(arc_bytes), 0)
                    .map_err(|error| {
                        ctx.fail_memory(&error);
                        TypeError
                    })?;
            }
            let val = same_kind_arc(final_tag, out);
            let charge =
                retain_string_charge(ctx, Some(scratch), arc_bytes, tag_bytes, &mut tag_charge)?;
            drop(tag_charge);
            return Ok(ChargedVal { val, charge });
        }
        F::SubStr => {
            let mut v = a0()?;
            let (st, l) = string_lang_arc(&v)?;
            let tag_bytes = lang_tag_bytes(&l);
            let start = Num::of(&*a1()?)?.to_double();
            let len = if args.len() > 2 {
                Some(f64::from(Num::of(&*a2()?)?.to_double()))
            } else {
                None
            };
            // XPath fn:substring semantics with rounding; find exact UTF-8 byte range
            // without allocating an intermediate `Vec<char>` or `String`.
            let start = round_half_up_double(start.into());
            let end = len.map(|l| start + round_half_up_double(l));
            let mut byte_range: Option<(usize, usize)> = None;
            for (i, (byte_idx, ch)) in st.char_indices().enumerate() {
                let p = (i + 1) as f64;
                if p >= start && end.is_none_or(|e| p < e) {
                    let next_end = byte_idx + ch.len_utf8();
                    match &mut byte_range {
                        Some((_, range_end)) => *range_end = next_end,
                        None => byte_range = Some((byte_idx, next_end)),
                    }
                }
            }
            let slice = match byte_range {
                Some((s, e)) => &st[s..e],
                None => "",
            };
            let arc_bytes = if slice.is_empty() {
                0
            } else {
                (slice.len() as u64).saturating_add(16)
            };
            let scratch = if arc_bytes > 0 {
                Some(ctx.charge(arc_bytes).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?)
            } else {
                None
            };
            let val = same_kind_arc(l, slice);
            let charge = retain_string_charge(ctx, scratch, arc_bytes, tag_bytes, &mut v._charge)?;
            drop(v);
            return Ok(ChargedVal { val, charge });
        }
        F::StrLen => {
            let v = a0()?;
            Val::V(Value::Integer(
                (v.string_arg()?.0.chars().count() as i64).into(),
            ))
        }
        F::Replace => {
            let mut v = a0()?;
            let (st, l) = string_lang_arc(&v)?;
            let tag_bytes = lang_tag_bytes(&l);
            let p = a1()?;
            let r = a2()?;
            let f = if args.len() > 3 {
                Some(arg_charged(args, 3, row, ctx)?)
            } else {
                None
            };
            let flags = f
                .as_deref()
                .map_or(Some(""), Value::as_str)
                .ok_or(TypeError)?;
            let rep_str = r.as_str().ok_or(TypeError)?;
            let literal_rep = flags.contains('q');
            let rep: Cow<'_, str> = if literal_rep {
                Cow::Borrowed(rep_str)
            } else {
                Cow::Owned(xpath_replacement(rep_str)?)
            };
            let output = ctx
                .with_regex(p.as_str().ok_or(TypeError)?, flags, |re| {
                    if re.matches_empty() {
                        return Ok(None);
                    }
                    if literal_rep {
                        re.replace_literal(ctx, st, &rep).map(Some)
                    } else {
                        re.replace(ctx, st, &rep).map(Some)
                    }
                })
                .and_then(|output| output.transpose())
                .map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?
                .flatten()
                .ok_or(TypeError)?;
            let arc_bytes = if output.is_empty() {
                0
            } else {
                (output.len() as u64).saturating_add(16)
            };
            let peak = (output.capacity() as u64).saturating_add(arc_bytes);
            let scratch = if peak > 0 {
                Some(ctx.charge(peak).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?)
            } else {
                None
            };
            let val = same_kind_arc(l, output);
            let charge = retain_string_charge(ctx, scratch, arc_bytes, tag_bytes, &mut v._charge)?;
            drop(v);
            return Ok(ChargedVal { val, charge });
        }
        F::UCase => {
            let mut v = a0()?;
            let (st, l) = string_lang_arc(&v)?;
            let tag_bytes = lang_tag_bytes(&l);
            let out_len: usize = st
                .chars()
                .map(|c| c.to_uppercase().map(char::len_utf8).sum::<usize>())
                .sum();
            let arc_bytes = if out_len > 0 {
                (out_len as u64).saturating_add(16)
            } else {
                0
            };
            let peak = (out_len as u64).saturating_add(arc_bytes);
            let scratch = if peak > 0 {
                Some(ctx.charge(peak).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?)
            } else {
                None
            };
            let out = uppercase_exact(st, out_len);
            let val = same_kind_arc(l, out);
            let charge = retain_string_charge(ctx, scratch, arc_bytes, tag_bytes, &mut v._charge)?;
            drop(v);
            return Ok(ChargedVal { val, charge });
        }
        F::LCase => {
            let mut v = a0()?;
            let (st, l) = string_lang_arc(&v)?;
            let tag_bytes = lang_tag_bytes(&l);
            // Final sigma `ς` (U+03C2) and regular `σ` (U+03C3) are both 2 UTF-8 bytes,
            // so summing `char::to_lowercase` byte lengths gives the exact output size.
            let out_len: usize = st
                .chars()
                .map(|c| c.to_lowercase().map(char::len_utf8).sum::<usize>())
                .sum();
            let arc_bytes = if out_len > 0 {
                (out_len as u64).saturating_add(16)
            } else {
                0
            };
            let peak = (out_len as u64).saturating_add(arc_bytes);
            let scratch = if peak > 0 {
                Some(ctx.charge(peak).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?)
            } else {
                None
            };
            let out = lowercase_exact(st, out_len);
            let val = same_kind_arc(l, out);
            let charge = retain_string_charge(ctx, scratch, arc_bytes, tag_bytes, &mut v._charge)?;
            drop(v);
            return Ok(ChargedVal { val, charge });
        }
        F::EncodeForUri => {
            let v = a0()?;
            let (st, _) = v.string_arg()?;
            const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
                .remove(b'-')
                .remove(b'_')
                .remove(b'.')
                .remove(b'~');
            let encoded_len: usize = st
                .as_bytes()
                .iter()
                .map(|&b| {
                    if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                        1
                    } else {
                        3
                    }
                })
                .sum();
            let arc_bytes = if encoded_len > 0 {
                (encoded_len as u64).saturating_add(16)
            } else {
                0
            };
            // Cover both the temporary `String` buffer and its `Arc<str>` copy while
            // the input argument's own charge remains live.
            let peak = (encoded_len as u64).saturating_add(arc_bytes);
            let charge = if peak > 0 {
                Some(ctx.charge(peak).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?)
            } else {
                None
            };
            let mut out = String::with_capacity(encoded_len);
            for chunk in percent_encoding::utf8_percent_encode(st, SET) {
                out.push_str(chunk);
            }
            let val = s(out);
            drop(v);
            if let Some(c) = &charge {
                let _ = c.resize(arc_bytes);
            }
            return Ok(ChargedVal { val, charge });
        }
        F::Contains | F::StrStarts | F::StrEnds | F::StrBefore | F::StrAfter => {
            let mut x = a0()?;
            let y = a1()?;
            let (xs, xl_ref) = x.string_arg_dir()?;
            let (ys, yl_ref) = y.string_arg_dir()?;
            if !compatible(xl_ref, yl_ref) {
                return Err(TypeError);
            }
            let (_, xl) = string_lang_arc(&x)?;
            let tag_bytes = lang_tag_bytes(&xl);
            match f {
                F::Contains => b(xs.contains(ys)),
                F::StrStarts => b(xs.starts_with(ys)),
                F::StrEnds => b(xs.ends_with(ys)),
                F::StrBefore => match xs.find(ys) {
                    Some(i) => {
                        let slice = &xs[..i];
                        let arc_bytes = if slice.is_empty() {
                            0
                        } else {
                            (slice.len() as u64).saturating_add(16)
                        };
                        let scratch = if arc_bytes > 0 {
                            Some(ctx.charge(arc_bytes).map_err(|error| {
                                ctx.fail_memory(&error);
                                TypeError
                            })?)
                        } else {
                            None
                        };
                        let val = same_kind_arc(xl, slice);
                        let charge = retain_string_charge(
                            ctx,
                            scratch,
                            arc_bytes,
                            tag_bytes,
                            &mut x._charge,
                        )?;
                        drop(x);
                        drop(y);
                        return Ok(ChargedVal { val, charge });
                    }
                    None => s(""),
                },
                _ => match xs.find(ys) {
                    Some(i) => {
                        let rest = &xs[i + ys.len()..];
                        let arc_bytes = if rest.is_empty() {
                            0
                        } else {
                            (rest.len() as u64).saturating_add(16)
                        };
                        let scratch = if arc_bytes > 0 {
                            Some(ctx.charge(arc_bytes).map_err(|error| {
                                ctx.fail_memory(&error);
                                TypeError
                            })?)
                        } else {
                            None
                        };
                        let val = same_kind_arc(xl, rest);
                        let charge = retain_string_charge(
                            ctx,
                            scratch,
                            arc_bytes,
                            tag_bytes,
                            &mut x._charge,
                        )?;
                        drop(x);
                        drop(y);
                        return Ok(ChargedVal { val, charge });
                    }
                    None => s(""),
                },
            }
        }
        F::Year | F::Month | F::Day | F::Hours | F::Minutes | F::Seconds | F::Timezone | F::Tz => {
            // An inline date or dateTime holds its components, which would otherwise
            // be written as text, parsed and recomputed from the timeline.
            if let Some(Expr::Var(var)) = args.first()
                && let id = row.get(*var)
                && matches!(id.tag(), Tag::Date | Tag::DateTime)
            {
                let (y, mo, d, h, mi) = crate::id::date_time_fields(id.payload());
                let time = id.tag() == Tag::DateTime;
                let int = |i: i64| Some(Val::V(Value::Integer(i.into())));
                if let Some(v) = match f {
                    F::Year => int(y),
                    F::Month => int(mo.into()),
                    F::Day => int(d.into()),
                    F::Hours => int(if time { h.into() } else { 0 }),
                    F::Minutes => int(if time { mi.into() } else { 0 }),
                    _ => None,
                } {
                    return Ok(ChargedVal::uncharged(v));
                }
            }
            let v = a0()?;
            let (y, mo, d, h, mi, se, tz) = match &*v {
                Value::DateTime(dt) => (
                    dt.year(),
                    dt.month(),
                    dt.day(),
                    dt.hour(),
                    dt.minute(),
                    dt.second(),
                    dt.timezone(),
                ),
                Value::Date(dt) => (
                    dt.year(),
                    dt.month(),
                    dt.day(),
                    0,
                    0,
                    Decimal::from(0),
                    dt.timezone(),
                ),
                Value::Time(t) => (0, 0, 0, t.hour(), t.minute(), t.second(), t.timezone()),
                _ => return Err(TypeError),
            };
            let int = |i: i64| Val::V(Value::Integer(i.into()));
            match f {
                F::Year => int(y),
                F::Month => int(mo as i64),
                F::Day => int(d as i64),
                F::Hours => int(h as i64),
                F::Minutes => int(mi as i64),
                F::Seconds => Val::V(Value::Decimal(se)),
                F::Timezone => Val::V(Value::DayTime(tz.ok_or(TypeError)?)),
                _ => s(match &*v {
                    Value::DateTime(dt) => dt
                        .timezone_offset()
                        .map(|t| t.to_string())
                        .unwrap_or_default(),
                    Value::Date(dt) => dt
                        .timezone_offset()
                        .map(|t| t.to_string())
                        .unwrap_or_default(),
                    Value::Time(dt) => dt
                        .timezone_offset()
                        .map(|t| t.to_string())
                        .unwrap_or_default(),
                    _ => String::new(),
                }),
            }
        }
        F::Now => Val::V(Value::DateTime(ctx.now())),
        F::Uuid => Val::V(Value::Iri(
            format!("urn:uuid:{}", uuid::Uuid::new_v4()).into(),
        )),
        F::StrUuid => s(uuid::Uuid::new_v4().to_string()),
        F::Md5 | F::Sha1 | F::Sha256 | F::Sha384 | F::Sha512 => {
            let v = a0()?;
            let st = v.as_str().ok_or(TypeError)?.as_bytes();
            use sha2::Digest;
            s(match f {
                F::Md5 => hex(&md5::Md5::digest(st)),
                F::Sha1 => hex(&sha1::Sha1::digest(st)),
                F::Sha256 => hex(&sha2::Sha256::digest(st)),
                F::Sha384 => hex(&sha2::Sha384::digest(st)),
                _ => hex(&sha2::Sha512::digest(st)),
            })
        }
        F::StrLang => {
            let v = a0()?;
            let l = a1()?;
            let st = v.as_str().ok_or(TypeError)?;
            let l_str = l.as_str().ok_or(TypeError)?;
            if l_str.is_empty() {
                return Err(TypeError);
            }
            let arc_bytes = (st.len() as u64)
                .saturating_add(l_str.len() as u64)
                .saturating_add(32);
            let charge = ctx.charge(arc_bytes).map_err(|error| {
                ctx.fail_memory(&error);
                TypeError
            })?;
            let val = Val::V(Value::Lang(st.into(), l_str.to_ascii_lowercase().into()));
            drop(v);
            drop(l);
            return Ok(ChargedVal {
                val,
                charge: Some(charge),
            });
        }
        F::StrDt => {
            let v = a0()?;
            let (dt_val, _dt_charge) = a1()?.into_parts();
            let st = v.as_str().ok_or(TypeError)?;
            let Value::Iri(dt) = dt_val else {
                return Err(TypeError);
            };
            let arc_bytes = (st.len() as u64)
                .saturating_add(dt.len() as u64)
                .saturating_add(32);
            let charge = ctx.charge(arc_bytes).map_err(|error| {
                ctx.fail_memory(&error);
                TypeError
            })?;
            let val = Val::V(Value::from_literal(&Literal::new_typed_literal(
                st,
                NamedNode::new_unchecked(&*dt),
            )));
            drop(v);
            drop(_dt_charge);
            return Ok(ChargedVal {
                val,
                charge: Some(charge),
            });
        }
        F::IsIri => b(ctx.kind(id0()?) == TermKind::Iri),
        F::IsBlank => b(ctx.kind(id0()?) == TermKind::BNode),
        F::IsLiteral => b(ctx.kind(id0()?) == TermKind::Literal),
        F::IsNumeric => {
            let v = a0()?;
            b(v.is_numeric())
        }
        F::Regex => {
            let v = a0()?;
            let (st, _) = v.string_arg()?;
            let p = a1()?;
            let f = if args.len() > 2 { Some(a2()?) } else { None };
            let flags = f
                .as_deref()
                .map_or(Some(""), Value::as_str)
                .ok_or(TypeError)?;
            b(ctx
                .with_regex(p.as_str().ok_or(TypeError)?, flags, |re| re.is_match(st))
                .map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?
                .ok_or(TypeError)?)
        }
        F::Custom(iri) => return extension_charged(iri.as_str(), args, row, ctx),
        // ---- SPARQL 1.2 -------------------------------------------------------------
        F::Triple => {
            let decode = ctx.charge(0).map_err(|e| {
                ctx.fail_memory(&e);
                TypeError
            })?;
            let term = |i: usize| -> EvalResult<Term> {
                let v = eval(&args[i], row, ctx)?;
                match v.id() {
                    Some(id) => ctx
                        .term_checked_into(id, &decode)
                        .map_err(|e| {
                            ctx.fail_memory(&e);
                            TypeError
                        })?
                        .ok_or(TypeError),
                    None => {
                        let val = v.value(ctx)?;
                        decode
                            .add(super::ctx::ValueCache::entry_bytes(&val))
                            .map_err(|e| {
                                ctx.fail_memory(&e);
                                TypeError
                            })?;
                        Ok(val.to_term())
                    }
                }
            };
            let s = match term(0)? {
                Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                _ => return Err(TypeError),
            };
            let Term::NamedNode(p) = term(1)? else {
                return Err(TypeError);
            };
            let o = term(2)?;
            let tr = Arc::new(oxrdf::Triple::new(s, p, o));
            let bytes = super::graph_triple_bytes(&tr);
            if !ctx.reserve_decode(usize::try_from(bytes).unwrap_or(usize::MAX)) {
                drop(tr);
                drop(decode);
                return Err(TypeError);
            }
            drop(decode);
            Val::V(Value::Triple(tr))
        }
        F::Subject | F::Predicate | F::Object => {
            let v = eval(&args[0], row, ctx)?;
            let decode = ctx.charge(0).map_err(|e| {
                ctx.fail_memory(&e);
                TypeError
            })?;
            let t = match v.id() {
                Some(id) => match ctx.term_checked_into(id, &decode).map_err(|e| {
                    ctx.fail_memory(&e);
                    TypeError
                })? {
                    Some(Term::Triple(t)) => *t,
                    _ => return Err(TypeError),
                },
                None => match v.value(ctx)? {
                    Value::Triple(t) => (*t).clone(),
                    _ => return Err(TypeError),
                },
            };
            let c: Term = match f {
                F::Subject => t.subject.into(),
                F::Predicate => Term::NamedNode(t.predicate),
                _ => t.object,
            };
            let id = ctx.intern_term(&c);
            drop(c);
            drop(decode);
            if ctx.has_memory_failure() {
                return Err(TypeError);
            }
            Val::Id(id)
        }
        F::IsTriple => {
            let v = eval(&args[0], row, ctx)?;
            b(match v.id() {
                Some(id) => ctx.kind(id) == TermKind::Triple,
                None => matches!(v.value(ctx)?, Value::Triple(_)),
            })
        }
        F::LangDir => match &*a0()? {
            Value::LangDir(_, _, d) => s(match d {
                oxrdf::BaseDirection::Ltr => "ltr",
                oxrdf::BaseDirection::Rtl => "rtl",
            }),
            v if v.is_literal() && !matches!(v, Value::Triple(_)) => s(""),
            _ => return Err(TypeError),
        },
        F::HasLang => b(matches!(&*a0()?, Value::Lang(..) | Value::LangDir(..))),
        F::HasLangDir => b(matches!(&*a0()?, Value::LangDir(..))),
        F::StrLangDir => {
            let (v, l, d) = (a0()?, a1()?, a2()?);
            let st = v.as_str().ok_or(TypeError)?;
            let l_str = l.as_str().ok_or(TypeError)?;
            let dir = match d.as_str().ok_or(TypeError)? {
                "ltr" => oxrdf::BaseDirection::Ltr,
                "rtl" => oxrdf::BaseDirection::Rtl,
                _ => return Err(TypeError),
            };
            if l_str.is_empty() {
                return Err(TypeError);
            }
            let arc_bytes = (st.len() as u64)
                .saturating_add(l_str.len() as u64)
                .saturating_add(32);
            let charge = ctx.charge(arc_bytes).map_err(|error| {
                ctx.fail_memory(&error);
                TypeError
            })?;
            let val = Val::V(Value::LangDir(
                st.into(),
                l_str.to_ascii_lowercase().into(),
                dir,
            ));
            drop(v);
            drop(l);
            drop(d);
            return Ok(ChargedVal {
                val,
                charge: Some(charge),
            });
        }
        #[allow(unreachable_patterns)]
        _ => return Err(TypeError),
    }))
}

pub const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
pub(super) const FN: &str = "http://www.w3.org/2005/xpath-functions#";
const MATH: &str = "http://www.w3.org/2005/xpath-functions/math#";
pub(super) const AFN: &str = "http://jena.apache.org/ARQ/function#";

/// Is `iri` a supported XSD cast function?
pub fn is_cast(iri: &str) -> bool {
    iri.strip_prefix(XSD).is_some_and(|l| {
        matches!(
            l,
            "string"
                | "boolean"
                | "integer"
                | "decimal"
                | "float"
                | "double"
                | "dateTime"
                | "date"
                | "time"
                | "duration"
                | "dayTimeDuration"
                | "yearMonthDuration"
                | "int"
                | "long"
                | "short"
                | "byte"
                | "nonPositiveInteger"
                | "negativeInteger"
                | "nonNegativeInteger"
                | "positiveInteger"
                | "unsignedLong"
                | "unsignedInt"
                | "unsignedShort"
                | "unsignedByte"
                | "anyURI"
                | "gYear"
                | "gYearMonth"
                | "gMonth"
                | "gMonthDay"
                | "gDay"
        )
    })
}

/// The range of an integer type derived from `xsd:integer` (XSD 1.1 §3.4.13–3.4.25),
/// as inclusive `i128` bounds.
fn integer_range(local: &str) -> Option<(i128, i128)> {
    Some(match local {
        "long" => (i64::MIN.into(), i64::MAX.into()),
        "int" => (i32::MIN.into(), i32::MAX.into()),
        "short" => (i16::MIN.into(), i16::MAX.into()),
        "byte" => (i8::MIN.into(), i8::MAX.into()),
        "nonPositiveInteger" => (i128::MIN, 0),
        "negativeInteger" => (i128::MIN, -1),
        "nonNegativeInteger" => (0, i128::MAX),
        "positiveInteger" => (1, i128::MAX),
        "unsignedLong" => (0, u64::MAX.into()),
        "unsignedInt" => (0, u32::MAX.into()),
        "unsignedShort" => (0, u16::MAX.into()),
        "unsignedByte" => (0, u8::MAX.into()),
        _ => return None,
    })
}

/// A cast to `xsd:gYear`, `gYearMonth`, `gMonth`, `gMonthDay` or `gDay` (`T`): from a
/// dateTime or a date, from the type itself, or from a string. The value is kept as a
/// literal of the type.
fn gregorian_cast<T>(v: &Value, lex: &str, from_str: bool, dt: &NamedNode) -> EvalResult<Val>
where
    T: FromStr + std::fmt::Display + TryFrom<DateTime> + TryFrom<Date>,
{
    let t: T = match v {
        Value::DateTime(d) => T::try_from(*d).map_err(|_| TypeError)?,
        Value::Date(d) => T::try_from(*d).map_err(|_| TypeError)?,
        _ if from_str => T::from_str(lex.trim()).map_err(|_| TypeError)?,
        _ => return Err(TypeError),
    };
    Ok(Val::V(Value::Other {
        lex: t.to_string().into(),
        dt: dt.as_str().into(),
    }))
}

/// Exact binary truncation of a finite `f64` towards zero for XPath float/double-to-integer
/// casts, avoiding `oxsdatatypes`'s intermediate `10^18` float scaling.
fn float_to_integer(x: f64) -> EvalResult<Value> {
    if !x.is_finite() {
        return Err(TypeError);
    }
    let t = x.trunc();
    // -2^63 is exact in f64 (i64::MIN); +2^63 is strictly above i64::MAX, so every finite
    // truncated f64 in [-2^63, 2^63) converts losslessly via `as i64`.
    if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&t) {
        Ok(Value::Integer(Integer::from(t as i64)))
    } else {
        Ok(Value::from_bigint(
            super::bignum::BigInt::from_f64_trunc(t).ok_or(TypeError)?,
        ))
    }
}

/// Uppercase `st` into an exact-capacity `String` so expanding Unicode mappings
/// (e.g. `ß` -> `SS`, `ﬁ` -> `FI`) never double the temporary buffer's capacity.
fn uppercase_exact(st: &str, out_len: usize) -> String {
    let mut out = String::with_capacity(out_len);
    for c in st.chars() {
        for uc in c.to_uppercase() {
            out.push(uc);
        }
    }
    debug_assert_eq!(out.len(), out_len);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SigmaClass {
    Ignorable,
    Cased,
    Other,
}

/// Classify `c` for Unicode `Final_Sigma` without heap allocations, matching Rust's
/// `str::to_lowercase` (`Case_Ignorable` first, then `Cased`).
fn sigma_class(c: char) -> SigmaClass {
    if super::case_ignorable::is_case_ignorable(c) {
        SigmaClass::Ignorable
    } else if c.is_lowercase()
        || c.is_uppercase()
        || c.to_lowercase().ne([c])
        || c.to_uppercase().ne([c])
    {
        SigmaClass::Cased
    } else {
        SigmaClass::Other
    }
}

fn is_final_sigma(st: &str, byte_idx: usize) -> bool {
    let before = st[..byte_idx]
        .chars()
        .rev()
        .find_map(|c| match sigma_class(c) {
            SigmaClass::Ignorable => None,
            SigmaClass::Cased => Some(true),
            SigmaClass::Other => Some(false),
        })
        .unwrap_or(false);
    if !before {
        return false;
    }
    let after = st[byte_idx + 'Σ'.len_utf8()..]
        .chars()
        .find_map(|c| match sigma_class(c) {
            SigmaClass::Ignorable => None,
            SigmaClass::Cased => Some(true),
            SigmaClass::Other => Some(false),
        })
        .unwrap_or(false);
    !after
}

/// Lowercase `st` into an exact-capacity `String` while preserving Rust's context-sensitive
/// Greek final-sigma (`Σ` -> `ς` / `σ`) behavior and avoiding geometric buffer growth.
fn lowercase_exact(st: &str, out_len: usize) -> String {
    let mut out = String::with_capacity(out_len);
    if !st.contains('Σ') {
        for c in st.chars() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    } else {
        for (byte_idx, c) in st.char_indices() {
            if c == 'Σ' {
                out.push(if is_final_sigma(st, byte_idx) {
                    'ς'
                } else {
                    'σ'
                });
            } else {
                for lc in c.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    debug_assert_eq!(out.len(), out_len);
    out
}

/// XSD casts while preserving live memory credit across identity `xsd:string` casts
/// that reuse the input's `Arc<str>` payload.
fn cast_charged<'c>(
    dt: &NamedNode,
    arg: ChargedArg<'_, 'c>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedVal<'c>> {
    let (v, charge) = arg.into_parts();
    if dt.as_str().strip_prefix(XSD) == Some("string") {
        let reused_arc = match &v {
            Value::Iri(i) => Some(i.clone()),
            Value::Str(s)
            | Value::Lang(s, _)
            | Value::LangDir(s, _, _)
            | Value::Other { lex: s, .. } => Some(s.clone()),
            _ => None,
        };
        if let Some(arc) = reused_arc {
            return Ok(ChargedVal {
                val: Val::V(Value::Str(arc)),
                charge,
            });
        }
    }
    let out = cast(dt, v, ctx)?;
    drop(charge);
    Ok(ChargedVal::uncharged(out))
}

/// XSD casts (SPARQL 17.5).
pub fn cast(dt: &NamedNode, v: Value, ctx: &Ctx) -> EvalResult<Val> {
    let local = dt.as_str().strip_prefix(XSD).ok_or(TypeError)?;
    if let Value::BNode(_) = v {
        return Err(TypeError);
    }
    if let Value::Iri(i) = &v {
        return if local == "string" {
            Ok(s(i.clone()))
        } else {
            Err(TypeError)
        };
    }
    if local == "string" {
        return Ok(match &v {
            Value::Float(f) => s(super::value::float_to_xpath_string(f32::from(*f))),
            Value::Double(d) => s(super::value::double_to_xpath_string(f64::from(*d))),
            _ => s(v.lexical()?),
        });
    }
    let lex = v.lexical()?;
    let from_str = matches!(v, Value::Str(_) | Value::Other { .. });
    let parsed = |dt: NamedNodeRef<'_>| -> EvalResult<Val> {
        let trimmed = lex.trim_matches([' ', '\t', '\n', '\r']);
        let val = Value::from_literal(&Literal::new_typed_literal(trimmed, dt));
        if matches!(val, Value::Other { .. }) {
            Err(TypeError)
        } else {
            Ok(Val::V(val))
        }
    };
    use oxrdf::NamedNodeRef;
    let num = Num::of(&v).ok();
    Ok(match local {
        "boolean" => match (&v, num) {
            (Value::Bool(x), _) => b(*x),
            (_, Some(_)) => b(v.ebv().unwrap_or(false)),
            _ if from_str => return parsed(xsd::BOOLEAN),
            _ => return Err(TypeError),
        },
        "integer" | "int" | "long" | "short" | "byte" | "nonPositiveInteger"
        | "negativeInteger" | "nonNegativeInteger" | "positiveInteger" | "unsignedLong"
        | "unsignedInt" | "unsignedShort" | "unsignedByte" => {
            let r = match (&v, num) {
                (Value::Bool(x), _) => Value::Integer((*x as i64).into()),
                (_, Some(Num::Integer(i))) => Value::Integer(i),
                (_, Some(Num::BigInteger(i))) => Value::from_bigint(i.clone()),
                (_, Some(Num::Decimal(d))) => Integer::try_from(d)
                    .map(Value::Integer)
                    .unwrap_or_else(|_| {
                        Value::from_bigint(
                            super::bignum::BigDec::from_oxs_decimal(d).trunc_to_bigint(),
                        )
                    }),
                (_, Some(Num::BigDecimal(d))) => Value::from_bigint(d.trunc_to_bigint()),
                (_, Some(Num::Float(f))) => float_to_integer(f64::from(f32::from(f)))?,
                (_, Some(Num::Double(d))) => float_to_integer(f64::from(d))?,
                _ if from_str => match parsed(xsd::INTEGER)? {
                    Val::V(v) => v,
                    _ => return Err(TypeError),
                },
                _ => return Err(TypeError),
            };
            if local == "integer" {
                Val::V(r)
            } else {
                // the derived type's range, and the literal keeps its datatype
                let in_range = match &r {
                    Value::Integer(i) => match integer_range(local) {
                        Some((lo, hi)) => (lo..=hi).contains(&i128::from(i64::from(*i))),
                        None => false,
                    },
                    Value::BigInteger(i) => super::value::integer_in_derived_range(i, dt.as_str()),
                    _ => return Err(TypeError),
                };
                if !in_range {
                    return Err(TypeError);
                }
                let lit = Literal::new_typed_literal(r.lexical()?.as_ref(), dt.clone());
                let id = ctx.intern_term(&Term::Literal(lit));
                // A refused intern gives `UNDEF`, which would equal the id of any other
                // refused cast, so the cast fails instead.
                if id.is_undef() {
                    return Err(TypeError);
                }
                Val::Dec(id, r)
            }
        }
        "anyURI" => match &v {
            Value::Str(x) => Val::V(Value::Other {
                lex: x.trim().into(),
                dt: dt.as_str().into(),
            }),
            Value::Other { lex, dt: d } if &**d == dt.as_str() => Val::V(Value::Other {
                lex: lex.clone(),
                dt: d.clone(),
            }),
            _ => return Err(TypeError),
        },
        "gYear" => return gregorian_cast::<GYear>(&v, &lex, from_str, dt),
        "gYearMonth" => return gregorian_cast::<GYearMonth>(&v, &lex, from_str, dt),
        "gMonth" => return gregorian_cast::<GMonth>(&v, &lex, from_str, dt),
        "gMonthDay" => return gregorian_cast::<GMonthDay>(&v, &lex, from_str, dt),
        "gDay" => return gregorian_cast::<GDay>(&v, &lex, from_str, dt),
        "decimal" => match (&v, num) {
            (Value::Bool(x), _) => Val::V(Value::Decimal((*x as i64).into())),
            (_, Some(Num::Integer(i))) => Val::V(Value::Decimal(i.into())),
            (_, Some(Num::BigInteger(i))) => Val::V(Value::from_bigdec(
                super::bignum::BigDec::from_bigint(i.clone()),
            )),
            (_, Some(Num::Decimal(d))) => Val::V(Value::Decimal(d)),
            (_, Some(Num::BigDecimal(d))) => Val::V(Value::from_bigdec(d.clone())),
            (_, Some(Num::Float(f))) => {
                let x = f32::from(f);
                let dec = super::bignum::BigDec::from_f32(x).ok_or(TypeError)?;
                Val::V(Value::from_bigdec(dec))
            }
            (_, Some(Num::Double(d))) => {
                let x = f64::from(d);
                let dec = super::bignum::BigDec::from_f64(x).ok_or(TypeError)?;
                Val::V(Value::from_bigdec(dec))
            }
            _ if from_str => return parsed(xsd::DECIMAL),
            _ => return Err(TypeError),
        },
        "float" => match (&v, num) {
            (Value::Bool(x), _) => Val::V(Value::Float(if *x { 1.0f32 } else { 0.0 }.into())),
            (_, Some(Num::BigInteger(i))) => Val::V(Value::Float(Float::from(i.to_f32()))),
            (_, Some(Num::BigDecimal(d))) => Val::V(Value::Float(Float::from(d.to_f32()))),
            (_, Some(n)) => Val::V(Value::Float(Float::from(n.to_double()))),
            _ if from_str => return parsed(xsd::FLOAT),
            _ => return Err(TypeError),
        },
        "double" => match (&v, num) {
            (Value::Bool(x), _) => Val::V(Value::Double(if *x { 1.0 } else { 0.0 }.into())),
            (_, Some(n)) => Val::V(Value::Double(n.to_double())),
            _ if from_str => return parsed(xsd::DOUBLE),
            _ => return Err(TypeError),
        },
        "dateTime" => match &v {
            Value::DateTime(d) => Val::V(Value::DateTime(*d)),
            Value::Date(d) => Val::V(Value::DateTime(
                DateTime::try_from(*d).map_err(|_| TypeError)?,
            )),
            _ if from_str => return parsed(xsd::DATE_TIME),
            _ => return Err(TypeError),
        },
        "date" => match &v {
            Value::Date(d) => Val::V(Value::Date(*d)),
            Value::DateTime(d) => Val::V(Value::Date(Date::try_from(*d).map_err(|_| TypeError)?)),
            _ if from_str => return parsed(xsd::DATE),
            _ => return Err(TypeError),
        },
        "time" => match &v {
            Value::Time(d) => Val::V(Value::Time(*d)),
            Value::DateTime(d) => Val::V(Value::Time(Time::from(*d))),
            _ if from_str => return parsed(xsd::TIME),
            _ => return Err(TypeError),
        },
        "duration" => match &v {
            Value::Duration(d) => Val::V(Value::Duration(*d)),
            Value::DayTime(d) => Val::V(Value::Duration((*d).into())),
            Value::YearMonth(d) => Val::V(Value::Duration((*d).into())),
            _ if from_str => return parsed(xsd::DURATION),
            _ => return Err(TypeError),
        },
        "dayTimeDuration" => match &v {
            Value::DayTime(d) => Val::V(Value::DayTime(*d)),
            Value::Duration(d) => Val::V(Value::DayTime(
                DayTimeDuration::try_from(*d).map_err(|_| TypeError)?,
            )),
            _ if from_str => return parsed(xsd::DAY_TIME_DURATION),
            _ => return Err(TypeError),
        },
        "yearMonthDuration" => match &v {
            Value::YearMonth(d) => Val::V(Value::YearMonth(*d)),
            Value::Duration(d) => Val::V(Value::YearMonth(
                YearMonthDuration::try_from(*d).map_err(|_| TypeError)?,
            )),
            _ if from_str => return parsed(xsd::YEAR_MONTH_DURATION),
            _ => return Err(TypeError),
        },
        _ => return Err(TypeError),
    })
}

/// Is `iri` a supported extension function (fn:, math:, afn:, cdt:, and with the `geo`
/// feature geof:, spatialF:)?
pub fn is_extension(iri: &str) -> bool {
    iri.starts_with(FN)
        || iri.starts_with(MATH)
        || iri.starts_with(AFN)
        || iri.starts_with(super::cdt::NS)
        || iri.starts_with(crate::vector::NS)
        || iri == super::svcfn::CACHE_RM
        || (cfg!(feature = "geo")
            && (iri.starts_with(crate::geo::vocab::GEOF)
                || iri.starts_with(crate::geo::vocab::SPATIALF)))
}

/// Admit and retain a freshly allocated string's `Arc<str>` payload after converting
/// from an owned `String` (covering both `out.capacity()` and the `Arc<str>` copy
/// while live).
pub(super) fn finish_charged_string<'c>(
    ctx: &'c Ctx,
    l: OwnedStringLang,
    out: String,
    scratch: super::ctx::Charge<'c>,
) -> EvalResult<ChargedVal<'c>> {
    let arc_bytes = if out.is_empty() {
        0
    } else {
        (out.len() as u64).saturating_add(16)
    };
    let tag_bytes = lang_tag_bytes(&l);
    let retained = arc_bytes.saturating_add(tag_bytes);
    if arc_bytes > 0 {
        scratch
            .cover((out.capacity() as u64).saturating_add(arc_bytes), 0)
            .map_err(|error| {
                ctx.fail_memory(&error);
                TypeError
            })?;
    }
    let val = same_kind_arc(l, out);
    scratch.resize(retained).map_err(|error| {
        ctx.fail_memory(&error);
        TypeError
    })?;
    Ok(ChargedVal {
        val,
        charge: (retained > 0).then_some(scratch),
    })
}

/// Stream string-join arguments one at a time, admitting every buffer growth and the
/// final `String` + `Arc<str>` overlap up front while retaining the `Arc<str>` charge.
fn join_charged_strings<'c>(
    sep: &str,
    indices: std::ops::Range<usize>,
    args: &[Expr],
    row: &Row<'_>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedVal<'c>> {
    let scratch = ctx.charge(0).map_err(|error| {
        ctx.fail_memory(&error);
        TypeError
    })?;
    let mut out = String::new();
    for (pos, i) in indices.enumerate() {
        let part = arg_charged(args, i, row, ctx)?;
        let st = part.lexical()?;
        let add_len = st.len().saturating_add(if pos > 0 { sep.len() } else { 0 });
        let next_len = out.len().saturating_add(add_len);
        if next_len > out.capacity() {
            let next_cap = next_len.max(out.capacity().saturating_mul(2));
            let realloc_peak = if out.capacity() > 0 {
                (out.capacity() as u64).saturating_add(next_cap as u64)
            } else {
                next_cap as u64
            };
            scratch.cover(realloc_peak, 0).map_err(|error| {
                ctx.fail_memory(&error);
                TypeError
            })?;
            out.reserve_exact(next_cap - out.len());
            let _ = scratch.resize(out.capacity() as u64);
        }
        if pos > 0 {
            out.push_str(sep);
        }
        out.push_str(&st);
    }
    finish_charged_string(ctx, None, out, scratch)
}

fn extension_charged<'c>(
    iri: &str,
    args: &[Expr],
    row: &Row<'_>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedVal<'c>> {
    if iri == super::svcfn::CACHE_RM {
        // the planner refuses a query without the right; this never removes for one
        if !ctx.service_cache_mgmt || args.len() > 1 {
            return Err(TypeError);
        }
        let id = match args.len() {
            0 => None,
            _ => match Num::of(&*arg_charged(args, 0, row, ctx)?)? {
                Num::Integer(n) => Some(i64::from(n)),
                _ => return Err(TypeError),
            },
        };
        let n = super::svcfn::cache_rm(ctx, id);
        return Ok(ChargedVal::uncharged(Val::V(Value::Integer(
            i64::try_from(n).unwrap_or(i64::MAX).into(),
        ))));
    }
    #[cfg(feature = "geo")]
    if let Some(r) = crate::geo::functions::call(iri, args, row, ctx) {
        return r.map(ChargedVal::uncharged);
    }
    if let Some(l) = iri.strip_prefix(super::cdt::NS) {
        return super::cdt::call(l, args, row, ctx).map(ChargedVal::uncharged);
    }
    let a = |i: usize| arg_charged(args, i, row, ctx);
    let dbl = |i: usize| -> EvalResult<f64> { Ok(Num::of(&*a(i)?)?.to_double().into()) };
    let d = |x: f64| Ok(ChargedVal::uncharged(Val::V(Value::Double(x.into()))));
    if let Some(l) = iri.strip_prefix(MATH) {
        return match l {
            "pi" => d(std::f64::consts::PI),
            "e" => d(std::f64::consts::E),
            "sqrt" => d(dbl(0)?.sqrt()),
            "exp" => d(dbl(0)?.exp()),
            "exp10" => d(10f64.powf(dbl(0)?)),
            "log" => d(dbl(0)?.ln()),
            "log10" => d(dbl(0)?.log10()),
            "pow" => d(dbl(0)?.powf(dbl(1)?)),
            "sin" => d(dbl(0)?.sin()),
            "cos" => d(dbl(0)?.cos()),
            "tan" => d(dbl(0)?.tan()),
            "asin" => d(dbl(0)?.asin()),
            "acos" => d(dbl(0)?.acos()),
            "atan" => d(dbl(0)?.atan()),
            "atan2" => d(dbl(0)?.atan2(dbl(1)?)),
            _ => Err(TypeError),
        };
    }
    let fb = |f: Function| builtin_charged(&f, args, row, ctx);
    // an xsd:integer argument (a precision, an index)
    let int = |i: usize| -> EvalResult<i64> {
        match Num::of(&*a(i)?)? {
            Num::Integer(n) => Ok(i64::from(n)),
            _ => Err(TypeError),
        }
    };
    // the timezone argument of the adjust functions: absent, a dayTimeDuration, or ""
    let tz = |i: usize| -> EvalResult<fnlib::TzArg> {
        if args.len() <= i {
            return Ok(fnlib::TzArg::Implicit);
        }
        Ok(match &*a(i)? {
            Value::DayTime(d) => fnlib::TzArg::Offset(*d),
            Value::Duration(d) => {
                fnlib::TzArg::Offset(DayTimeDuration::try_from(*d).map_err(|_| TypeError)?)
            }
            Value::Str(x) if x.is_empty() => fnlib::TzArg::Remove,
            _ => return Err(TypeError),
        })
    };
    let v = |x: Value| Ok(ChargedVal::uncharged(Val::V(x)));
    if let Some(l) = iri.strip_prefix(FN) {
        if let Some(part) = l.strip_suffix("-from-duration") {
            return v(fnlib::duration_part(&*a(0)?, part)?);
        }
        if let Some(kind) = l
            .strip_prefix("adjust-")
            .and_then(|k| k.strip_suffix("-to-timezone"))
        {
            return v(fnlib::adjust(&*a(0)?, tz(1)?, Some(kind))?);
        }
        return match l {
            "round" if args.len() == 2 => v(fnlib::round(Num::of(&*a(0)?)?, int(1)?, false)?),
            "round-half-to-even" => {
                let p = if args.len() > 1 { int(1)? } else { 0 };
                v(fnlib::round(Num::of(&*a(0)?)?, p, true)?)
            }
            "numeric-mod" => v(fnlib::numeric_mod(Num::of(&*a(0)?)?, Num::of(&*a(1)?)?)?),
            "numeric-integer-divide" => v(fnlib::numeric_integer_divide(
                Num::of(&*a(0)?)?,
                Num::of(&*a(1)?)?,
            )?),
            "dateTime" => v(fnlib::date_time(&*a(0)?, &*a(1)?)?),
            "timezone-from-date" | "timezone-from-time" => fb(Function::Timezone),
            // ARQ's names for the date and dateTime accessors
            "years-from-date" | "years-from-dateTime" => fb(Function::Year),
            "months-from-date" | "months-from-dateTime" => fb(Function::Month),
            "days-from-date" | "days-from-dateTime" => fb(Function::Day),
            "implicit-timezone" => v(Value::DayTime(DayTimeDuration::default())),
            "normalize-unicode" => {
                let x = a(0)?;
                let (st, _) = x.string_arg()?;
                let form = if args.len() > 1 {
                    Some(a(1)?.string_arg()?.0.to_string())
                } else {
                    None
                };
                // NFD/NFKD expansion is bounded by 4x UTF-8 bytes; pre-admit before normalizing.
                let est = (st.len() as u64).saturating_mul(4).saturating_add(16);
                let scratch = ctx.charge(est).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?;
                let out = fnlib::normalize_unicode(st, form.as_deref())?;
                let res = finish_charged_string(ctx, None, out, scratch);
                drop(x);
                res
            }
            "error" => Err(TypeError),
            "string-length" => fb(Function::StrLen),
            "substring" => fb(Function::SubStr),
            "upper-case" => fb(Function::UCase),
            "lower-case" => fb(Function::LCase),
            "contains" => fb(Function::Contains),
            "starts-with" => fb(Function::StrStarts),
            "ends-with" => fb(Function::StrEnds),
            "substring-before" => fb(Function::StrBefore),
            "substring-after" => fb(Function::StrAfter),
            "concat" => fb(Function::Concat),
            "matches" => fb(Function::Regex),
            "replace" => fb(Function::Replace),
            "encode-for-uri" => fb(Function::EncodeForUri),
            "abs" => fb(Function::Abs),
            "ceiling" => fb(Function::Ceil),
            "floor" => fb(Function::Floor),
            "round" => fb(Function::Round),
            "year-from-dateTime" | "year-from-date" => fb(Function::Year),
            "month-from-dateTime" | "month-from-date" => fb(Function::Month),
            "day-from-dateTime" | "day-from-date" => fb(Function::Day),
            "hours-from-dateTime" | "hours-from-time" => fb(Function::Hours),
            "minutes-from-dateTime" | "minutes-from-time" => fb(Function::Minutes),
            "seconds-from-dateTime" | "seconds-from-time" => fb(Function::Seconds),
            "timezone-from-dateTime" => fb(Function::Timezone),
            "normalize-space" => {
                let mut x = a(0)?;
                let (st, l) = string_lang_arc(&x)?;
                let tag_bytes = lang_tag_bytes(&l);
                let mut out_len = 0usize;
                for (words, w) in st.split_whitespace().enumerate() {
                    if words > 0 {
                        out_len += 1;
                    }
                    out_len += w.len();
                }
                let arc_bytes = if out_len > 0 {
                    (out_len as u64).saturating_add(16)
                } else {
                    0
                };
                let peak = (out_len as u64).saturating_add(arc_bytes);
                let scratch = if peak > 0 {
                    Some(ctx.charge(peak).map_err(|error| {
                        ctx.fail_memory(&error);
                        TypeError
                    })?)
                } else {
                    None
                };
                let mut out = String::with_capacity(out_len);
                for (i, w) in st.split_whitespace().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(w);
                }
                let val = same_kind_arc(l, out);
                let charge =
                    retain_string_charge(ctx, scratch, arc_bytes, tag_bytes, &mut x._charge)?;
                drop(x);
                Ok(ChargedVal { val, charge })
            }
            "string-join" => {
                let sep_arg = if args.len() > 1 {
                    Some(a(args.len() - 1)?)
                } else {
                    None
                };
                let sep = match &sep_arg {
                    Some(s_arg) => s_arg.lexical()?,
                    None => Arc::from(""),
                };
                let count = args.len().saturating_sub(1).max(1);
                join_charged_strings(&sep, 0..count, args, row, ctx)
            }
            "not" => Ok(ChargedVal::uncharged(b(!a(0)?.ebv()?))),
            "boolean" => Ok(ChargedVal::uncharged(b(a(0)?.ebv()?))),
            "format-number" => {
                if !(2..=3).contains(&args.len()) {
                    return Err(TypeError);
                }
                let value = match Num::of(&*a(0)?)? {
                    Num::Integer(i) => super::fnformat::FormatValue::Integer(i64::from(i).into()),
                    Num::BigInteger(i) => match i.to_i128() {
                        Some(v) => super::fnformat::FormatValue::Integer(v),
                        None => super::fnformat::FormatValue::Double(i.to_f64()),
                    },
                    n => super::fnformat::FormatValue::Double(f64::from(n.to_double())),
                };
                let picture_arg = a(1)?;
                let picture = picture_arg.as_str().ok_or(TypeError)?;
                let locale_arg = if args.len() == 3 { Some(a(2)?) } else { None };
                let locale = match &locale_arg {
                    Some(g) => Some(g.as_str().ok_or(TypeError)?),
                    None => None,
                };
                let scratch = ctx.charge(0).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?;
                let mut admit = |bytes: u64| {
                    scratch.cover(bytes, 0).map_err(|error| {
                        ctx.fail_memory(&error);
                        TypeError
                    })
                };
                let out =
                    super::fnformat::format_number_checked(value, picture, locale, &mut admit)?;
                drop(locale_arg);
                drop(picture_arg);
                finish_charged_string(ctx, None, out, scratch)
            }
            // ARQ's key: the string and the collation, base64-encoded
            "collation-key" => {
                let x = a(0)?;
                let c_arg = if args.len() > 1 { Some(a(1)?) } else { None };
                let x_lex = x.lexical()?;
                let c_lex = match &c_arg {
                    Some(c) => c.lexical()?,
                    None => Arc::from(""),
                };
                let text_len = x_lex.len().saturating_add(1).saturating_add(c_lex.len());
                let b64_len = fnlib::base64_mime_len(text_len);
                let dt_str = "http://www.w3.org/2001/XMLSchema#base64Binary";
                let arc_bytes = (b64_len as u64)
                    .saturating_add(dt_str.len() as u64)
                    .saturating_add(32);
                let peak = (text_len as u64)
                    .saturating_add(b64_len as u64)
                    .saturating_add(arc_bytes);
                let scratch = ctx.charge(peak).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?;
                let text = format!("{x_lex}@{c_lex}");
                let b64 = fnlib::base64_mime(text.as_bytes());
                debug_assert_eq!(b64.len(), b64_len);
                drop(text);
                let val = Val::V(Value::Other {
                    lex: b64.into(),
                    dt: dt_str.into(),
                });
                drop(x);
                drop(c_arg);
                let _ = scratch.resize(arc_bytes);
                Ok(ChargedVal {
                    val,
                    charge: Some(scratch),
                })
            }
            "apply" => dynamic_call_charged(args, row, ctx),
            _ => Err(TypeError),
        };
    }
    if let Some(l) = iri
        .strip_prefix(crate::vector::NS)
        .filter(|l| l.starts_with("cypher"))
    {
        let arg = |i| arg_charged(args, i, row, ctx).map(ChargedArg::into_parts);
        return super::cypher::call(l, args.len(), arg, ctx);
    }
    if let Some(l) = iri.strip_prefix(crate::vector::NS) {
        use crate::vector::{self, Metric};
        // a well-typed spk:vector literal, or a type error
        let vec_arg = |i: usize| -> EvalResult<Vec<f32>> {
            match &*a(i)? {
                Value::Other { lex, dt } => match vector::parse_typed(lex, dt) {
                    Some(v) => v.map_err(|_| TypeError),
                    None => Err(TypeError),
                },
                _ => Err(TypeError),
            }
        };
        let pair = |m: Metric| -> EvalResult<ChargedVal<'c>> {
            let (x, y) = (vec_arg(0)?, vec_arg(1)?);
            let s =
                vector::score(m, &x, vector::norm(&x), &y, vector::norm(&y)).ok_or(TypeError)?;
            d(s as f64)
        };
        return match l {
            "cosine" => pair(Metric::Cosine),
            "dot" => pair(Metric::Dot),
            "euclidean" => pair(Metric::Euclidean),
            "dimension" => Ok(ChargedVal::uncharged(Val::V(Value::Integer(
                (vec_arg(0)?.len() as i64).into(),
            )))),
            _ => Err(TypeError),
        };
    }
    if let Some(l) = iri.strip_prefix(AFN) {
        return match l {
            "strlen" => fb(Function::StrLen),
            "substr" | "substring" => {
                let x = a(0)?;
                let st = x.string_arg()?.0;
                let end = if args.len() > 2 { Some(int(2)?) } else { None };
                let scratch = ctx
                    .charge((st.len() as u64).saturating_mul(2).saturating_add(16))
                    .map_err(|error| {
                        ctx.fail_memory(&error);
                        TypeError
                    })?;
                let out = fnlib::java_substring(st, int(1)?, end)?;
                let res = finish_charged_string(ctx, None, out, scratch);
                drop(x);
                res
            }
            "sha1sum" => {
                use sha1::Digest;
                Ok(ChargedVal::uncharged(s(hex(&sha1::Sha1::digest(
                    a(0)?.lexical()?.as_bytes(),
                )))))
            }
            "uuid" => fb(Function::Uuid),
            "struuid" => fb(Function::StrUuid),
            "evenInteger" => match Num::of(&*a(0)?)? {
                Num::Integer(n) => Ok(ChargedVal::uncharged(b(i64::from(n) % 2 == 0))),
                Num::BigInteger(n) => Ok(ChargedVal::uncharged(b(n.is_even()))),
                _ => Err(TypeError),
            },
            "langeq" => {
                let x = a(0)?;
                let tag = match &*x {
                    Value::Lang(_, t) | Value::LangDir(_, t, _) => t.to_string(),
                    v if v.is_literal() => String::new(),
                    _ => return Err(TypeError),
                };
                let range = a(1)?;
                Ok(ChargedVal::uncharged(b(lang_matches(
                    &tag,
                    range.as_str().ok_or(TypeError)?,
                ))))
            }
            "date" => {
                let x = a(0)?;
                let lex = x.as_str().ok_or(TypeError)?;
                let b = lex.as_bytes();
                let shape = b.len() == 10
                    && b[4] == b'-'
                    && b[7] == b'-'
                    && b.iter()
                        .enumerate()
                        .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
                if !shape {
                    return Err(TypeError);
                }
                DateTime::from_str(&format!("{lex}T00:00:00Z"))
                    .map(|d| ChargedVal::uncharged(Val::V(Value::DateTime(d))))
                    .map_err(|_| TypeError)
            }
            "timezone" => v(Value::DayTime(DayTimeDuration::default())),
            "adjust-to-timezone" => v(fnlib::adjust(&*a(0)?, tz(1)?, None)?),
            "localname" | "namespace" => {
                let x = a(0)?;
                let Value::Iri(i) = &*x else {
                    return Err(TypeError);
                };
                // Jena's split: the local name is the longest NCName at the end
                let cut = fnlib::split_xml(i);
                let slice = if l == "localname" {
                    &i[cut..]
                } else {
                    &i[..cut]
                };
                let arc_bytes = if slice.is_empty() {
                    0
                } else {
                    (slice.len() as u64).saturating_add(16)
                };
                let charge = if arc_bytes > 0 {
                    Some(ctx.charge(arc_bytes).map_err(|error| {
                        ctx.fail_memory(&error);
                        TypeError
                    })?)
                } else {
                    None
                };
                let val = s(slice);
                drop(x);
                Ok(ChargedVal { val, charge })
            }
            "sprintf" => {
                if args.len() < 2 {
                    return Err(TypeError);
                }
                let format_arg = a(0)?;
                let format = format_arg.lexical()?;
                let arg_count = args.len() - 1;
                let arg_vec_bytes = (arg_count as u64).saturating_mul(
                    (std::mem::size_of::<ChargedArg<'_, '_>>()
                        + std::mem::size_of::<super::fnformat::Arg<'_>>())
                        as u64,
                );
                let arg_scratch = ctx.charge(arg_vec_bytes).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?;
                let mut arg_guards = Vec::with_capacity(arg_count);
                for i in 1..args.len() {
                    arg_guards.push(a(i)?);
                }
                let mut values = Vec::with_capacity(arg_guards.len());
                for g in &arg_guards {
                    values.push(sprintf_arg_charged(g, &arg_scratch, ctx)?);
                }
                let out_scratch = ctx.charge(0).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?;
                let mut admit = |bytes: u64| {
                    out_scratch.cover(bytes, 0).map_err(|error| {
                        ctx.fail_memory(&error);
                        TypeError
                    })
                };
                let out = super::fnformat::sprintf_checked(&format, &values, &mut admit)?;
                drop(values);
                drop(arg_guards);
                drop(arg_scratch);
                drop(format);
                drop(format_arg);
                finish_charged_string(ctx, None, out, out_scratch)
            }
            "system-timezone" => v(Value::DayTime(DayTimeDuration::new(
                super::localtz::local_offset(),
            ))),
            "nowtz" => v(fnlib::adjust(
                &Value::DateTime(ctx.now()),
                fnlib::TzArg::Offset(DayTimeDuration::new(super::localtz::local_offset())),
                None,
            )?),
            "version" => Ok(ChargedVal::uncharged(s(env!("CARGO_PKG_VERSION")))),
            // ARQ's sort key orders by the collation's rules; here by code point
            "collation" => {
                let (x, charge) = a(1)?.into_parts();
                let reused_arc = match &x {
                    Value::Iri(s)
                    | Value::Str(s)
                    | Value::Lang(s, _)
                    | Value::LangDir(s, _, _)
                    | Value::Other { lex: s, .. } => Some(s.clone()),
                    _ => None,
                };
                if let Some(arc) = reused_arc {
                    Ok(ChargedVal {
                        val: Val::V(Value::Str(arc)),
                        charge,
                    })
                } else {
                    Ok(ChargedVal::uncharged(s(x.lexical()?)))
                }
            }
            // a function by its IRI, as fn:apply
            "eval" => dynamic_call_charged(args, row, ctx),
            // ARQ prints the argument or the time; a server has no console for it
            "print" | "execTime" => Ok(ChargedVal::uncharged(b(true))),
            "wait" => {
                let ms = u64::try_from(int(0)?).map_err(|_| TypeError)?;
                let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
                while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
                    if left.is_zero() || ctx.check().is_err() {
                        break;
                    }
                    std::thread::sleep(left.min(std::time::Duration::from_millis(20)));
                }
                Ok(ChargedVal::uncharged(b(true)))
            }
            "now" => fb(Function::Now),
            "sqrt" => d(dbl(0)?.sqrt()),
            "pi" => d(std::f64::consts::PI),
            "e" => d(std::f64::consts::E),
            "min" | "max" => {
                let (x, x_charge) = a(0)?.into_parts();
                let (y, y_charge) = a(1)?.into_parts();
                let o = compare(&x, &y)?.ok_or(TypeError)?;
                let pick_x = if l == "min" {
                    o != Ordering::Greater
                } else {
                    o != Ordering::Less
                };
                if pick_x {
                    drop(y);
                    drop(y_charge);
                    Ok(ChargedVal {
                        val: Val::V(x),
                        charge: x_charge,
                    })
                } else {
                    drop(x);
                    drop(x_charge);
                    Ok(ChargedVal {
                        val: Val::V(y),
                        charge: y_charge,
                    })
                }
            }
            "strjoin" => {
                let sep_arg = a(0)?;
                let sep = sep_arg.lexical()?;
                join_charged_strings(&sep, 1..args.len(), args, row, ctx)
            }
            "bnode" => {
                let id = eval(args.first().ok_or(TypeError)?, row, ctx)?.into_id(ctx);
                if ctx.kind(id) != TermKind::BNode {
                    return Err(TypeError);
                }
                Ok(ChargedVal::uncharged(s(
                    crate::store::bnode_for(id).as_str()
                )))
            }
            _ => Err(TypeError),
        };
    }
    if is_cast(iri) {
        return cast_charged(&NamedNode::new_unchecked(iri), a(0)?, ctx);
    }
    Err(TypeError)
}

pub(super) fn is_dynamic_call(iri: &str) -> bool {
    iri.strip_prefix(FN) == Some("apply") || iri.strip_prefix(AFN) == Some("eval")
}

/// ARQ's `fn:apply` and `afn:eval`: call the extension function or cast whose IRI the
/// first argument is with the other arguments.
fn dynamic_call_charged<'c>(
    args: &[Expr],
    row: &Row<'_>,
    ctx: &'c Ctx,
) -> EvalResult<ChargedVal<'c>> {
    let f = eval(args.first().ok_or(TypeError)?, row, ctx)?.value(ctx)?;
    let Value::Iri(iri) = f else {
        return Err(TypeError);
    };
    let rest = &args[1..];
    if is_cast(&iri) {
        let x = arg_charged(rest, 0, row, ctx)?;
        return cast_charged(&NamedNode::new_unchecked(&*iri), x, ctx);
    }
    if let Some(descriptor) = ctx.extensions.as_ref().and_then(|r| r.scalar(&iri)) {
        return registered(descriptor, rest, row, ctx).map(ChargedVal::uncharged);
    }
    // the dynamic functions themselves are not called this way, so that a call cannot
    // nest without end, and neither is se:cacheRm, whose right the planner checks on
    // the calls it can see
    if !is_extension(&iri)
        || iri.ends_with("#apply")
        || iri.ends_with("#eval")
        || &*iri == super::svcfn::CACHE_RM
    {
        return Err(TypeError);
    }
    extension_charged(&iri, rest, row, ctx)
}

/// An `afn:sprintf` argument as ARQ hands it to Java: numbers, dates and dateTimes,
/// strings and booleans as themselves, a language-tagged string as its tag, and any
/// other term as its string in quotes. Borrows strings and tags directly and admits
/// any owned fallback copy before allocating.
fn sprintf_arg_charged<'a>(
    v: &'a Value,
    arg_scratch: &super::ctx::Charge<'_>,
    ctx: &Ctx,
) -> EvalResult<super::fnformat::Arg<'a>> {
    use super::fnformat::Arg;
    Ok(match v {
        Value::Integer(i) => Arg::Integer(i64::from(*i).into()),
        Value::BigInteger(i) => match i.to_i128() {
            Some(v) => Arg::Integer(v),
            None => Arg::Double(i.to_f64()),
        },
        Value::Decimal(d) => Arg::Decimal(*d),
        Value::BigDecimal(d) => Arg::Double(d.to_f64()),
        Value::Double(d) => Arg::Double(f64::from(*d)),
        Value::Float(f) => Arg::Float(f32::from(*f)),
        Value::DateTime(d) => Arg::Date(*d),
        Value::Date(d) => match DateTime::try_from(*d) {
            Ok(d) => Arg::Date(d),
            Err(_) => {
                arg_scratch.add(64).map_err(|error| {
                    ctx.fail_memory(&error);
                    TypeError
                })?;
                Arg::Str(Cow::Owned(d.to_string()))
            }
        },
        Value::Str(x) => Arg::Str(Cow::Borrowed(x.as_ref())),
        Value::Bool(x) => Arg::Bool(*x),
        Value::Lang(_, l) | Value::LangDir(_, l, _) => Arg::Str(Cow::Borrowed(l.as_ref())),
        v => {
            let lex = v.lexical().unwrap_or_default();
            let need = (lex.len() as u64).saturating_add(2);
            arg_scratch.add(need).map_err(|error| {
                ctx.fail_memory(&error);
                TypeError
            })?;
            let mut quoted = String::with_capacity(lex.len() + 2);
            quoted.push('"');
            quoted.push_str(&lex);
            quoted.push('"');
            Arg::Str(Cow::Owned(quoted))
        }
    })
}

/// Compile a spargebra expression. `var` maps variable names to ids; `subst` provides
/// constant substitutions (EXISTS evaluation); `exists` builds EXISTS specs.
pub struct Compiler<'a> {
    pub ctx: &'a Ctx,
    pub subst: &'a FxHashMap<VarId, Id>,
    pub exists: &'a dyn Fn(&GraphPattern) -> Arc<ExistsSpec>,
}

impl Compiler<'_> {
    pub fn compile(&self, e: &Expression) -> Expr {
        let exists =
            |pattern: &GraphPattern| Ok::<_, std::convert::Infallible>((self.exists)(pattern));
        match compile_expression(
            self.ctx,
            self.subst,
            &exists,
            &|_| Ok(()),
            &|name| Ok(self.ctx.var(name)),
            e,
        ) {
            Ok(compiled) => compiled,
            Err(uninhabited) => match uninhabited {},
        }
    }
}

pub(super) fn compile_expression<T>(
    ctx: &Ctx,
    subst: &FxHashMap<VarId, Id>,
    exists: &dyn Fn(&GraphPattern) -> std::result::Result<Arc<ExistsSpec>, T>,
    admit: &dyn Fn(&Expression) -> std::result::Result<(), T>,
    variable: &dyn Fn(&str) -> std::result::Result<VarId, T>,
    e: &Expression,
) -> std::result::Result<Expr, T> {
    use Expression as E;
    admit(e)?;
    let compile = |e: &Expression| compile_expression(ctx, subst, exists, admit, variable, e);
    let bx = |e: &Expression| compile(e).map(Box::new);
    let compile_list = |items: &[Expression]| -> std::result::Result<Vec<Expr>, T> {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(compile(item)?);
        }
        Ok(out)
    };
    Ok(match e {
        E::NamedNode(n) => Expr::Const(ctx.intern_term(&Term::NamedNode(n.clone()))),
        E::Literal(l) => {
            let t = Term::Literal(ctx.query_literal(l).into_owned());
            let id = ctx.intern_term(&t);
            if id.is_inline() {
                Expr::Const(id)
            } else {
                Expr::Lit(id, Value::from_term(&t))
            }
        }
        E::Variable(v) => {
            let id = variable(v.as_str())?;
            match subst.get(&id) {
                Some(c) => Expr::Const(*c),
                None => Expr::Var(id),
            }
        }
        E::Or(a, c) => Expr::Or(bx(a)?, bx(c)?),
        E::And(a, c) => Expr::And(bx(a)?, bx(c)?),
        E::Equal(a, c) => Expr::Eq(bx(a)?, bx(c)?),
        E::SameTerm(a, c) => Expr::SameTerm(bx(a)?, bx(c)?),
        E::Greater(a, c) => Expr::Cmp(bx(a)?, bx(c)?, CmpOp::Gt),
        E::GreaterOrEqual(a, c) => Expr::Cmp(bx(a)?, bx(c)?, CmpOp::Ge),
        E::Less(a, c) => Expr::Cmp(bx(a)?, bx(c)?, CmpOp::Lt),
        E::LessOrEqual(a, c) => Expr::Cmp(bx(a)?, bx(c)?, CmpOp::Le),
        E::In(a, l) => Expr::in_expr(ctx, bx(a)?, compile_list(l)?),
        E::Add(a, c) => Expr::Arith(bx(a)?, bx(c)?, ArithOp::Add),
        E::Subtract(a, c) => Expr::Arith(bx(a)?, bx(c)?, ArithOp::Sub),
        E::Multiply(a, c) => Expr::Arith(bx(a)?, bx(c)?, ArithOp::Mul),
        E::Divide(a, c) => Expr::Arith(bx(a)?, bx(c)?, ArithOp::Div),
        E::UnaryPlus(a) => Expr::Pos(bx(a)?),
        E::UnaryMinus(a) => Expr::Neg(bx(a)?),
        E::Not(a) => Expr::Not(bx(a)?),
        E::Exists(p) => Expr::Exists(exists(p)?),
        E::Bound(v) => {
            let id = variable(v.as_str())?;
            if subst.contains_key(&id) {
                Expr::Const(Id::from_bool(true))
            } else {
                Expr::Bound(id)
            }
        }
        E::If(a, c, d) => Expr::If(bx(a)?, bx(c)?, bx(d)?),
        E::Coalesce(l) => Expr::Coalesce(compile_list(l)?),
        E::FunctionCall(f, args) => {
            // Resolve a literal callback IRI exactly as a direct call. A computed
            // target keeps the dynamic dispatch and the registry-wide guard.
            if let Function::Custom(name) = f
                && is_dynamic_call(name.as_str())
                && let Some((E::NamedNode(target), rest)) = args.split_first()
                && let Some(desc) = ctx
                    .extensions
                    .as_ref()
                    .and_then(|r| r.scalar(target.as_str()))
            {
                return Ok(Expr::Call(
                    Func::Registered(desc.clone()),
                    compile_list(rest)?,
                ));
            }
            let args = compile_list(args)?;
            let f = match f {
                Function::Custom(n) if is_cast(n.as_str()) => Func::Cast(n.clone()),
                Function::Custom(n) => {
                    match ctx.extensions.as_ref().and_then(|r| r.scalar(n.as_str())) {
                        Some(d) => Func::Registered(d.clone()),
                        None => Func::Ext(n.as_str().to_string()),
                    }
                }
                f => Func::Builtin(f.clone()),
            };
            Expr::Call(f, args)
        }
    })
}

#[cfg(test)]
mod exists_admission_tests {
    use super::*;

    #[test]
    fn filter_description_releases_each_term_and_propagates_refusal() {
        let store = crate::store::Store::in_memory(Default::default());
        let mut ctx = Ctx::new(store.snapshot());
        let id = ctx.intern_term(&Term::Literal(oxrdf::Literal::new_simple_literal(
            "x".repeat(8192),
        )));
        let expr = Expr::Eq(Box::new(Expr::Const(id)), Box::new(Expr::Const(id)));
        ctx.mem_limit = ctx.live_bytes() + 80 * 1024;
        let before = ctx.live_bytes();
        let rendered = expr.filter_description(&ctx).unwrap();
        assert_eq!(rendered.len(), expr.description_bytes(&ctx).unwrap());
        assert_eq!(ctx.live_bytes(), before);
        let held = ctx.charge(64 * 1024).unwrap();
        assert!(matches!(
            expr.filter_description(&ctx),
            Err(crate::Error::BudgetExceeded(_))
        ));
        drop(held);
        assert_eq!(ctx.live_bytes(), before);
    }

    #[test]
    fn deep_exists_nested_variable_rehash_refuses_before_allocating_the_new_table() {
        use sparkles_budget::sizes::{table_bytes, table_capacity};
        let variables: Vec<_> = (0..3_600)
            .map(|i| oxrdf::Variable::new_unchecked(format!("v{i}")))
            .collect();
        let store = crate::store::Store::in_memory(Default::default());
        let mut ctx = Ctx::new(store.snapshot());
        for var in &variables {
            ctx.var(var.as_str());
        }
        let pattern = GraphPattern::Values {
            variables,
            bindings: Vec::new(),
        };
        let old = table_bytes(table_capacity(3_584), size_of::<VarId>());
        let new = table_bytes(table_capacity(3_585), size_of::<VarId>());
        let scratch_room = 56 << 10;
        assert!(old < scratch_room && old + new > scratch_room);
        ctx.mem_limit = ExistsSpec::ordinary_pattern_bytes(&pattern) + scratch_room as u64;
        let admission = ctx.charge(0).unwrap();
        let largest = crate::test_alloc::record_largest(|| {
            let spec = ExistsSpec::compile_ordinary_with_admission(
                &ctx,
                &pattern,
                None,
                super::super::plan::ActiveGraph::Default,
                &FxHashMap::default(),
                &FxHashSet::default(),
                Some(&admission),
            );
            assert!(matches!(spec, Err(crate::error::Error::BudgetExceeded(_))));
        });
        assert!(largest < new, "rehash allocated {largest} bytes");
        assert_eq!(ctx.live_bytes(), 0);
    }

    #[test]
    fn inline_integer_arith_neg_and_abs_handle_boundaries_and_overflow() {
        let store = crate::store::Store::in_memory(Default::default());
        let ctx = Ctx::new(store.snapshot());
        let v = ctx.var("v");
        let max_inline = (1i64 << 59) - 1;
        let min_inline = -(1i64 << 59);
        let mut t = crate::sparql::Table::new(vec![v]);
        t.cols[0] = vec![
            Id::from_i64(42).unwrap(),
            Id::from_i64(-42).unwrap(),
            Id::from_i64(max_inline).unwrap(),
            Id::from_i64(min_inline).unwrap(),
        ];
        t.len = 4;
        let map = t.var_map(ctx.nvars());
        let eval_row = |expr: &Expr, i: usize| -> Value {
            let row = Row {
                table: &t,
                i,
                map: &map,
                dec: None,
                exists: None,
            };
            let id = eval(expr, &row, &ctx).unwrap().into_id(&ctx);
            ctx.value(id).unwrap()
        };

        // ABS(?v - 100000) stays inline for ordinary values and overflows cleanly past 60 bits
        let sub_abs = Expr::Call(
            Func::Builtin(Function::Abs),
            vec![Expr::Arith(
                Box::new(Expr::Var(v)),
                Box::new(Expr::Const(Id::from_i64(100_000).unwrap())),
                ArithOp::Sub,
            )],
        );
        assert_eq!(
            eval_row(&sub_abs, 0).to_term(),
            Value::Integer(99_958.into()).to_term()
        );
        assert_eq!(
            eval_row(&sub_abs, 1).to_term(),
            Value::Integer(100_042.into()).to_term()
        );
        assert_eq!(
            eval_row(&sub_abs, 3).to_term(),
            Value::Integer((1i64 << 59).checked_add(100_000).unwrap().into()).to_term()
        );

        // Negation and ABS at min_inline overflow 60-bit inline Id and fall back to interned Integer
        let neg = Expr::Neg(Box::new(Expr::Var(v)));
        let abs = Expr::Call(Func::Builtin(Function::Abs), vec![Expr::Var(v)]);
        assert_eq!(
            eval_row(&neg, 0).to_term(),
            Value::Integer((-42).into()).to_term()
        );
        assert_eq!(
            eval_row(&neg, 3).to_term(),
            Value::Integer((1i64 << 59).into()).to_term()
        );
        assert_eq!(
            eval_row(&abs, 3).to_term(),
            Value::Integer((1i64 << 59).into()).to_term()
        );

        // Addition/multiplication overflow past 60-bit and 64-bit bounds falls back to BigInt
        let add1 = Expr::Arith(
            Box::new(Expr::Var(v)),
            Box::new(Expr::Const(Id::from_i64(1).unwrap())),
            ArithOp::Add,
        );
        assert_eq!(
            eval_row(&add1, 2).to_term(),
            Value::Integer((1i64 << 59).into()).to_term()
        );
        let mul_big = Expr::Arith(Box::new(Expr::Var(v)), Box::new(Expr::Var(v)), ArithOp::Mul);
        let expected_sq = (max_inline as i128 * max_inline as i128).to_string();
        assert_eq!(
            eval_row(&mul_big, 2).to_term(),
            Term::Literal(oxrdf::Literal::new_typed_literal(
                expected_sq,
                oxrdf::vocab::xsd::INTEGER
            ))
        );

        // Division still promotes integer / integer -> decimal
        let div2 = Expr::Arith(
            Box::new(Expr::Var(v)),
            Box::new(Expr::Const(Id::from_i64(4).unwrap())),
            ArithOp::Div,
        );
        assert!(matches!(eval_row(&div2, 0), Value::Decimal(_)));
    }

    #[test]
    fn case_conversion_exact_capacity_matches_std_including_final_sigma() {
        let dotted = "İ".repeat(60_000);
        let samples = [
            "",
            "Hello World",
            "ΟΔΥΣΣΕΥΣ",
            "Σ",
            "Α'Σ",
            "Α'Σ'Α",
            "Α Σ",
            "ʰΣ",
            "aʰΣ",
            "aΣʰ",
            "Straße ﬁle İΣ",
            dotted.as_str(),
        ];
        for s in samples {
            let l_len: usize = s
                .chars()
                .map(|c| c.to_lowercase().map(char::len_utf8).sum::<usize>())
                .sum();
            let l_out = lowercase_exact(s, l_len);
            assert_eq!(l_out, s.to_lowercase(), "lowercase mismatch for {s:?}");
            assert_eq!(
                l_out.capacity(),
                l_out.len(),
                "lowercase over-allocated for len {}",
                s.len()
            );
            let u_len: usize = s
                .chars()
                .map(|c| c.to_uppercase().map(char::len_utf8).sum::<usize>())
                .sum();
            let u_out = uppercase_exact(s, u_len);
            assert_eq!(u_out, s.to_uppercase(), "uppercase mismatch for {s:?}");
            assert_eq!(
                u_out.capacity(),
                u_out.len(),
                "uppercase over-allocated for len {}",
                s.len()
            );
        }
        // Exhaustively verify zero-allocation `sigma_class` matches Rust's `str::to_lowercase`
        // across every Unicode scalar value.
        for cp in 0u32..=0x10_FFFF {
            let Some(c) = char::from_u32(cp) else {
                continue;
            };
            let mut buf = [0u8; 8];
            let n = c.encode_utf8(&mut buf).len();
            let s_len = 'Σ'.encode_utf8(&mut buf[n..]).len();
            let pair = std::str::from_utf8(&buf[..n + s_len]).unwrap();
            let expected = if pair.to_lowercase().ends_with('ς') {
                SigmaClass::Cased
            } else {
                let mut buf2 = [0u8; 9];
                buf2[0] = b'a';
                buf2[1..1 + n + s_len].copy_from_slice(&buf[..n + s_len]);
                let triple = std::str::from_utf8(&buf2[..1 + n + s_len]).unwrap();
                if triple.to_lowercase().ends_with('ς') {
                    SigmaClass::Ignorable
                } else {
                    SigmaClass::Other
                }
            };
            assert!(
                sigma_class(c) == expected,
                "sigma_class mismatch at U+{cp:04X}"
            );
        }
    }

    #[test]
    fn lang_of_lcase_reuses_tag_arc_and_enforces_budget_near_limit() {
        use spargebra::algebra::Function;

        let store = crate::store::Store::in_memory(Default::default());
        let tag: Arc<str> = Arc::from(format!("en-{}", "x".repeat(100 << 10)));
        let expected_tag_bytes = (tag.len() as u64) + 16;
        let table = super::super::table::Table::new(Vec::new());
        let row = Row {
            map: &[],
            table: &table,
            i: 0,
            dec: None,
            exists: None,
        };

        for lex in ["", "ABC"] {
            let lit = Value::Lang(Arc::from(lex), tag.clone());
            let expr = Expr::Call(
                Func::Builtin(Function::Lang),
                vec![Expr::Call(
                    Func::Builtin(Function::LCase),
                    vec![Expr::Lit(Id::UNDEF, lit)],
                )],
            );

            // Budget fits one copy of the 100 KiB tag (plus small lexical scratch) but
            // not a fresh tag copy: must reuse the exact tag Arc and keep it charged.
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = 128 << 10;
            let cv = eval_charged(&expr, &row, &ctx).expect("fits 128 KiB when reusing tag Arc");
            match &cv.val {
                Val::V(Value::Str(out_tag)) => {
                    assert!(
                        Arc::ptr_eq(out_tag, &tag),
                        "expected LANG(LCASE(?tagged)) to reuse the existing tag Arc"
                    );
                }
                other => panic!("expected Value::Str tag, got {other:?}"),
            }
            let held = cv
                .charge
                .as_ref()
                .expect("LANG(LCASE(?tagged)) must retain tag credit")
                .bytes();
            assert_eq!(held, expected_tag_bytes);
            drop(cv);
            assert_eq!(ctx.live_bytes(), 0);

            // Tight 64 KiB budget cannot hold the 100 KiB tag: must refuse cleanly.
            let mut tight = Ctx::new(store.snapshot());
            tight.mem_limit = 64 << 10;
            let res = eval_charged(&expr, &row, &tight);
            assert!(res.is_err());
            assert!(
                tight.has_memory_failure(),
                "expected memory refusal for LANG(LCASE({lex:?}@100KiB)) under 64 KiB budget"
            );
        }
    }

    #[test]
    fn collation_key_and_formatters_admit_actual_output_lengths() {
        let input = vec![b'a'; 50_001];
        assert_eq!(fnlib::base64_mime_len(50_001), 68_422);
        let mime = fnlib::base64_mime(&input);
        assert_eq!(mime.len(), 68_422);
        assert_eq!(mime.capacity(), 68_422);

        let store = crate::store::Store::in_memory(Default::default());
        let table = super::super::table::Table::new(Vec::new());
        let row = Row {
            map: &[],
            table: &table,
            i: 0,
            dec: None,
            exists: None,
        };

        // fn:collation-key retains the full MIME length including 76-char CRLF breaks.
        let ctx = Ctx::new(store.snapshot());
        let ckey_expr = Expr::Call(
            Func::Ext(format!("{FN}collation-key")),
            vec![Expr::Lit(Id::UNDEF, Value::Str("a".repeat(50_000).into()))],
        );
        let cv = eval_charged(&ckey_expr, &row, &ctx).unwrap();
        let held = cv.charge.as_ref().expect("collation-key charge").bytes();
        let expected_min =
            68_422 + "http://www.w3.org/2001/XMLSchema#base64Binary".len() as u64 + 32;
        assert!(
            held >= expected_min,
            "collation-key retained {held} bytes, expected >= {expected_min}"
        );
        drop(cv);
        assert_eq!(ctx.live_bytes(), 0);

        // afn:sprintf("%600000s", "x") must refuse before allocating the 600 KB buffer.
        let mut tight = Ctx::new(store.snapshot());
        tight.mem_limit = 512 << 10;
        let sp_expr = Expr::Call(
            Func::Ext(format!("{AFN}sprintf")),
            vec![
                Expr::Lit(Id::UNDEF, Value::Str("%600000s".into())),
                Expr::Lit(Id::UNDEF, Value::Str("x".into())),
            ],
        );
        let largest_sp = crate::test_alloc::record_largest(|| {
            assert!(eval_charged(&sp_expr, &row, &tight).is_err());
        });
        assert!(tight.has_memory_failure());
        assert!(
            largest_sp < (64 << 10),
            "sprintf allocated {largest_sp} bytes before refusing"
        );

        // afn:sprintf with 600,000 '0' flags before `1s` parses borrowed slices with zero
        // parser heap allocation instead of growing a ~1 MiB spec/remainder buffer.
        let mut tight_flags = Ctx::new(store.snapshot());
        tight_flags.mem_limit = 512 << 10;
        let sp_flags_expr = Expr::Call(
            Func::Ext(format!("{AFN}sprintf")),
            vec![
                Expr::Lit(
                    Id::UNDEF,
                    Value::Str(format!("%{}1s", "0".repeat(600_000)).into()),
                ),
                Expr::Lit(Id::UNDEF, Value::Str("x".into())),
            ],
        );
        let largest_flags = crate::test_alloc::record_largest(|| {
            let cv = eval_charged(&sp_flags_expr, &row, &tight_flags).unwrap();
            assert!(matches!(&cv.val, Val::V(Value::Str(s)) if &**s == "x"));
        });
        assert!(
            largest_flags < (64 << 10),
            "sprintf flag parser allocated {largest_flags} bytes"
        );

        // afn:sprintf with many arguments must admit arg/value Vec capacities before allocating.
        let mut tight_args = Ctx::new(store.snapshot());
        tight_args.mem_limit = 64 << 10;
        let mut many_args = Vec::with_capacity(4097);
        many_args.push(Expr::Lit(Id::UNDEF, Value::Str("%s".into())));
        for _ in 0..4096 {
            many_args.push(Expr::Lit(Id::UNDEF, Value::Integer(1.into())));
        }
        let sp_many_expr = Expr::Call(Func::Ext(format!("{AFN}sprintf")), many_args);
        let largest_many = crate::test_alloc::record_largest(|| {
            assert!(eval_charged(&sp_many_expr, &row, &tight_args).is_err());
        });
        assert!(tight_args.has_memory_failure());
        assert!(
            largest_many < (64 << 10),
            "sprintf arg vectors allocated {largest_many} bytes before refusing"
        );

        // fn:format-number with a 600 KiB digit picture, optional engineering width, or 600 KiB
        // quoted prefix must refuse before allocating; a huge locale must not allocate either.
        let mut tight_fn = Ctx::new(store.snapshot());
        tight_fn.mem_limit = 512 << 10;
        let fn_expr = Expr::Call(
            Func::Ext(format!("{FN}format-number")),
            vec![
                Expr::Lit(Id::UNDEF, Value::Integer(1.into())),
                Expr::Lit(Id::UNDEF, Value::Str("0".repeat(600_000).into())),
            ],
        );
        let largest_fn = crate::test_alloc::record_largest(|| {
            assert!(eval_charged(&fn_expr, &row, &tight_fn).is_err());
        });
        assert!(tight_fn.has_memory_failure());
        assert!(
            largest_fn < (64 << 10),
            "format-number digit picture allocated {largest_fn} bytes before refusing"
        );

        // Optional engineering width (`###...0E0` with `0.1e0`) shifts mantissa to `max_int`
        // digits and must be refused before rendering under a 512 KiB budget.
        let mut tight_fn_eng = Ctx::new(store.snapshot());
        tight_fn_eng.mem_limit = 512 << 10;
        let fn_eng_expr = Expr::Call(
            Func::Ext(format!("{FN}format-number")),
            vec![
                Expr::Lit(Id::UNDEF, Value::Double(0.1e0_f64.into())),
                Expr::Lit(
                    Id::UNDEF,
                    Value::Str(format!("{}0E0", "#".repeat(600_000)).into()),
                ),
            ],
        );
        let largest_fn_eng = crate::test_alloc::record_largest(|| {
            assert!(eval_charged(&fn_eng_expr, &row, &tight_fn_eng).is_err());
        });
        assert!(tight_fn_eng.has_memory_failure());
        assert!(
            largest_fn_eng < (64 << 10),
            "format-number engineering width allocated {largest_fn_eng} bytes before refusing"
        );

        let mut tight_fn_pfx = Ctx::new(store.snapshot());
        tight_fn_pfx.mem_limit = 512 << 10;
        let fn_pfx_expr = Expr::Call(
            Func::Ext(format!("{FN}format-number")),
            vec![
                Expr::Lit(Id::UNDEF, Value::Integer(1.into())),
                Expr::Lit(
                    Id::UNDEF,
                    Value::Str(format!("'{}'0", "a".repeat(600_000)).into()),
                ),
            ],
        );
        let largest_fn_pfx = crate::test_alloc::record_largest(|| {
            assert!(eval_charged(&fn_pfx_expr, &row, &tight_fn_pfx).is_err());
        });
        assert!(tight_fn_pfx.has_memory_failure());
        assert!(
            largest_fn_pfx < (64 << 10),
            "format-number quoted prefix allocated {largest_fn_pfx} bytes before refusing"
        );

        let mut tight_fn_loc = Ctx::new(store.snapshot());
        tight_fn_loc.mem_limit = 512 << 10;
        let fn_loc_expr = Expr::Call(
            Func::Ext(format!("{FN}format-number")),
            vec![
                Expr::Lit(Id::UNDEF, Value::Integer(1.into())),
                Expr::Lit(Id::UNDEF, Value::Str("0".into())),
                Expr::Lit(
                    Id::UNDEF,
                    Value::Str(format!("en-{}", "x".repeat(600_000)).into()),
                ),
            ],
        );
        let largest_fn_loc = crate::test_alloc::record_largest(|| {
            let cv = eval_charged(&fn_loc_expr, &row, &tight_fn_loc).unwrap();
            assert!(matches!(&cv.val, Val::V(Value::Str(s)) if &**s == "1"));
        });
        assert!(
            largest_fn_loc < (64 << 10),
            "format-number locale allocated {largest_fn_loc} bytes"
        );
    }

    #[test]
    fn iri_in_set_compiles_charges_and_matches_scalar_fallback() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};

        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:hit0> <urn:p> <urn:hit250> .\n<urn:miss> <urn:p> <urn:other> .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        let make_iris = |n: usize| -> Vec<Expression> {
            (0..n)
                .map(|i| Expression::NamedNode(NamedNode::new_unchecked(format!("urn:hit{i}"))))
                .collect()
        };

        let ctx = Arc::new(Ctx::new(store.snapshot()));
        ctx.attach_owner();
        let subst = FxHashMap::default();
        let no_exists = |_: &GraphPattern| -> Arc<ExistsSpec> { unreachable!() };
        let compiler = Compiler {
            ctx: &ctx,
            subst: &subst,
            exists: &no_exists,
        };
        let lhs = Expression::Variable(oxrdf::Variable::new_unchecked("x"));

        // Short list (< threshold) stays linear without allocating a hash set.
        let short_in = compiler.compile(&Expression::In(
            Box::new(lhs.clone()),
            make_iris(IRI_IN_HASH_THRESHOLD - 1),
        ));
        assert!(matches!(&short_in, Expr::In(_, _, None)));

        // Long mixed list (containing a literal or expression) stays linear.
        let mut mixed_items = make_iris(IRI_IN_HASH_THRESHOLD);
        mixed_items.push(Expression::Literal(Literal::from(42i64)));
        let mixed_in = compiler.compile(&Expression::In(Box::new(lhs.clone()), mixed_items));
        assert!(matches!(&mixed_in, Expr::In(_, _, None)));

        // Long numeric list around 2^53 stays linear (never hashed canonically).
        let mut num_items: Vec<Expression> = (0..IRI_IN_HASH_THRESHOLD)
            .map(|i| Expression::Literal(Literal::from(i as i64)))
            .collect();
        num_items.push(Expression::Literal(Literal::from(9_007_199_254_740_992i64)));
        let num_in = compiler.compile(&Expression::In(Box::new(lhs.clone()), num_items));
        assert!(matches!(&num_in, Expr::In(_, _, None)));

        // 500-IRI all-constant list builds a pre-admitted IriInSet and charges memory.
        let before = ctx.live_bytes();
        let long_in = compiler.compile(&Expression::In(Box::new(lhs.clone()), make_iris(500)));
        let (list_ref, set_arc) = match &long_in {
            Expr::In(_, list, Some(set)) => (list.clone(), Arc::clone(set)),
            _ => panic!("expected compiled IriInSet"),
        };
        assert_eq!(set_arc.len(), 500);
        assert_eq!(set_arc.bytes(), IriInSet::estimated_bytes(500));
        assert!(
            ctx.live_bytes() >= before + set_arc.bytes(),
            "live bytes {} must cover IriInSet {}",
            ctx.live_bytes(),
            set_arc.bytes()
        );

        // Differential parity between hashed IriInSet and unhashed scalar list on diverse inputs.
        let scalar_in = Expr::In(Box::new(Expr::Var(ctx.var("x"))), list_ref, None);
        let x_var = ctx.var("x");
        let long_iri_str = format!("urn:long:{}", "a".repeat(300));
        let stored_hit = ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked("urn:hit0")));
        let local_hit = ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked("urn:hit499")));
        let stored_miss = ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked("urn:miss")));
        let bnode = ctx.intern_term(&Term::BlankNode(oxrdf::BlankNode::new_unchecked("b1")));
        let int_lit = ctx.intern_term(&Term::Literal(Literal::from(9_007_199_254_740_993i64)));
        let nan_lit = ctx.intern_term(&Term::Literal(Literal::from(f64::NAN)));
        let custom_lit = ctx.intern_term(&Term::Literal(Literal::new_typed_literal(
            "abc",
            NamedNode::new_unchecked("urn:custom"),
        )));
        let invalid_int = ctx.intern_term(&Term::Literal(Literal::new_typed_literal(
            "not-an-int",
            xsd::INTEGER,
        )));

        let test_ids = [
            Id::UNDEF,
            stored_hit,
            local_hit,
            stored_miss,
            bnode,
            int_lit,
            nan_lit,
            custom_lit,
            invalid_int,
        ];
        let mut table = Table::new(vec![x_var]);
        for id in test_ids {
            table.push_row(&[id]);
        }
        let map = vec![Some(0); (x_var as usize) + 1];
        for (i, &id) in test_ids.iter().enumerate() {
            let row = Row {
                table: &table,
                i,
                map: &map,
                dec: None,
                exists: None,
            };
            let hashed = eval(&long_in, &row, &ctx).map(|v| v.into_id(&ctx));
            let scalar = eval(&scalar_in, &row, &ctx).map(|v| v.into_id(&ctx));
            assert_eq!(hashed, scalar, "row {i} id={id:?}");
            if id.is_undef() {
                assert!(hashed.is_err(), "unbound must error");
            }
        }

        // Dynamic Val::V(Value::Iri) matching, non-matching, and >256-byte long IRI.
        let dyn_cases = [
            (
                Expr::Call(
                    Func::Builtin(Function::Iri),
                    vec![Expr::Lit(Id::UNDEF, Value::Str("urn:hit250".into()))],
                ),
                true,
            ),
            (
                Expr::Call(
                    Func::Builtin(Function::Iri),
                    vec![Expr::Lit(Id::UNDEF, Value::Str("urn:hit499".into()))],
                ),
                true,
            ),
            (
                Expr::Call(
                    Func::Builtin(Function::Iri),
                    vec![Expr::Lit(Id::UNDEF, Value::Str("urn:absent".into()))],
                ),
                false,
            ),
            (
                Expr::Call(
                    Func::Builtin(Function::Iri),
                    vec![Expr::Lit(Id::UNDEF, Value::Str(long_iri_str.into()))],
                ),
                false,
            ),
        ];
        let empty_table = Table::unit();
        let empty_row = Row {
            table: &empty_table,
            i: 0,
            map: &[],
            dec: None,
            exists: None,
        };
        for (dyn_lhs, expected) in dyn_cases {
            let hashed_expr = Expr::In(
                Box::new(dyn_lhs.clone()),
                match &scalar_in {
                    Expr::In(_, l, _) => l.clone(),
                    _ => unreachable!(),
                },
                Some(Arc::clone(&set_arc)),
            );
            let scalar_expr = Expr::In(
                Box::new(dyn_lhs),
                match &scalar_in {
                    Expr::In(_, l, _) => l.clone(),
                    _ => unreachable!(),
                },
                None,
            );
            let h = eval(&hashed_expr, &empty_row, &ctx).unwrap().into_id(&ctx);
            let s = eval(&scalar_expr, &empty_row, &ctx).unwrap().into_id(&ctx);
            assert_eq!(h, s);
            assert_eq!(h, Id::from_bool(expected));
        }

        // Tight memory budget refuses IriInSet pre-admission without allocating it,
        // falling back cleanly to scalar evaluation.
        let set_bytes = IriInSet::estimated_bytes(500);
        let mut tight_inner = Ctx::new(store.snapshot());
        tight_inner.mem_limit = set_bytes / 2;
        let tight = Arc::new(tight_inner);
        tight.attach_owner();
        let stored_only_list: Vec<Expr> = (0..500).map(|_| Expr::Const(stored_hit)).collect();
        let tight_in = Expr::in_expr(&tight, Box::new(Expr::Const(stored_hit)), stored_only_list);
        assert!(
            matches!(&tight_in, Expr::In(_, _, None)),
            "tight budget must skip IriInSet allocation and fall back to scalar"
        );
        assert!(
            tight.mem_peak() <= tight.mem_limit,
            "peak {} exceeded tight limit {}",
            tight.mem_peak(),
            tight.mem_limit
        );
        let res = eval(&tight_in, &empty_row, &tight).unwrap().into_id(&tight);
        assert_eq!(res, Id::from_bool(true));
    }

    #[test]
    fn iri_in_set_releases_live_charge_on_drop_before_and_after_attach_owner() {
        use crate::store::{Store, StoreOptions};

        let store = Store::in_memory(StoreOptions::default());
        let make_list = |ctx: &Ctx| -> Vec<Expr> {
            (0..500)
                .map(|i| {
                    Expr::Const(ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked(
                        format!("urn:release:{i}"),
                    ))))
                })
                .collect()
        };

        // 1. Pre-attachment (eager / initial Auto planning before `ctx.attach_owner()`).
        let unattached = Ctx::new(store.snapshot());
        let list_unattached = make_list(&unattached);
        let before_unattached = unattached.live_bytes();
        let expr_unattached = Expr::in_expr(
            &unattached,
            Box::new(Expr::Var(unattached.var("x"))),
            list_unattached,
        );
        let expected_bytes = match &expr_unattached {
            Expr::In(_, _, Some(set)) => set.bytes(),
            _ => panic!("expected compiled IriInSet before attach_owner"),
        };
        assert_eq!(
            unattached.live_bytes(),
            before_unattached + expected_bytes,
            "pre-attachment IriInSet must charge live bytes"
        );
        drop(expr_unattached);
        assert_eq!(
            unattached.live_bytes(),
            before_unattached,
            "dropping pre-attachment IriInSet must release its live charge"
        );

        // 2. Post-attachment (shared cursor / runtime EXISTS planning).
        let attached = Arc::new(Ctx::new(store.snapshot()));
        attached.attach_owner();
        let list_attached = make_list(&attached);
        let before_attached = attached.live_bytes();
        let expr_attached = Expr::in_expr(
            &attached,
            Box::new(Expr::Var(attached.var("x"))),
            list_attached,
        );
        let expected_bytes_attached = match &expr_attached {
            Expr::In(_, _, Some(set)) => set.bytes(),
            _ => panic!("expected compiled IriInSet after attach_owner"),
        };
        assert_eq!(
            attached.live_bytes(),
            before_attached + expected_bytes_attached,
            "attached IriInSet must charge live bytes"
        );
        drop(expr_attached);
        assert_eq!(
            attached.live_bytes(),
            before_attached,
            "dropping attached IriInSet must release its live charge"
        );
    }

    #[test]
    fn computed_long_iri_in_and_not_in_fall_back_to_scalar_when_probe_scratch_refused() {
        use crate::store::{Store, StoreOptions};

        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        let list: Vec<Expr> =
            (0..16)
                .map(|i| {
                    Expr::Const(ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked(
                        format!("urn:short:{i}"),
                    ))))
                })
                .collect();
        // Long computed IRI (> 4 KiB) whose optional key-copy scratch exceeds the tight cap
        // below, while the scalar loop compares the already-computed `Value::Iri` string
        // directly against the short RHS IRIs without copying the long LHS.
        let long_iri: Arc<str> = format!("urn:long-miss:{}", "a".repeat(8192)).into();
        let lhs = Expr::Call(
            Func::Builtin(Function::Iri),
            vec![Expr::Lit(Id::UNDEF, Value::Str(long_iri))],
        );
        let hashed_in = Expr::in_expr(&ctx, Box::new(lhs.clone()), list.clone());
        assert!(matches!(&hashed_in, Expr::In(_, _, Some(_))));
        let scalar_in = Expr::In(Box::new(lhs), list, None);
        let hashed_not_in = Expr::Not(Box::new(hashed_in.clone()));
        let scalar_not_in = Expr::Not(Box::new(scalar_in.clone()));

        // Allow LHS evaluation and short RHS decodes, but refuse the 8 KiB probe key copy.
        ctx.mem_limit = ctx.live_bytes().saturating_add(4096);

        let empty_table = Table::unit();
        let row = Row {
            table: &empty_table,
            i: 0,
            map: &[],
            dec: None,
            exists: None,
        };
        let h_in = eval(&hashed_in, &row, &ctx).unwrap().into_id(&ctx);
        let s_in = eval(&scalar_in, &row, &ctx).unwrap().into_id(&ctx);
        assert_eq!(h_in, Id::from_bool(false));
        assert_eq!(h_in, s_in);
        assert!(
            !ctx.has_memory_failure(),
            "optional probe scratch refusal must not latch fatal memory failure"
        );

        let h_not = eval(&hashed_not_in, &row, &ctx).unwrap().into_id(&ctx);
        let s_not = eval(&scalar_not_in, &row, &ctx).unwrap().into_id(&ctx);
        assert_eq!(h_not, Id::from_bool(true));
        assert_eq!(h_not, s_not);
        assert!(!ctx.has_memory_failure());
    }

    #[test]
    fn long_over_1mib_iri_in_and_reifier_match_do_not_scan_delta_vocab() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};

        let store = Store::in_memory(StoreOptions::default());
        // Seed one base vocabulary entry (`Tag::Vocab`) first, then populate 2,000 visible
        // delta vocabulary entries (`Tag::Delta`) plus one >1 MiB delta IRI via UPDATE.
        store
            .load_base(&[Source::from_bytes(
                b"<urn:base:0> <urn:p> <urn:v:base> .\n".to_vec(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let huge_hit = format!(
            "urn:huge-hit:{}",
            "h".repeat(crate::vocab::PREPARED_PROBE_BYTES + 64)
        );
        // Same byte length as `huge_hit` so `iri.len() <= max_delta_iri_len` triggers
        // `over_delta_probe` on a miss too.
        let huge_miss = format!(
            "urn:huge-mis:{}",
            "m".repeat(crate::vocab::PREPARED_PROBE_BYTES + 64)
        );
        assert_eq!(huge_hit.len(), huge_miss.len());
        let mut ins = String::from("INSERT DATA {\n");
        for i in 0..2000 {
            ins.push_str(&format!("  <urn:delta:{i}> <urn:p> <urn:v:{i}> .\n"));
        }
        ins.push_str(&format!("  <{huge_hit}> <urn:p> <urn:v:hit> .\n"));
        ins.push('}');
        crate::sparql::update::update(&store, &ins, &crate::sparql::QueryOptions::default())
            .unwrap();

        let ctx = Ctx::new(store.snapshot());
        let short_delta_list: Vec<Expr> =
            (0..16)
                .map(|i| {
                    Expr::Const(ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked(
                        format!("urn:delta:{i}"),
                    ))))
                })
                .collect();
        let mut mixed_huge_list = short_delta_list[..15].to_vec();
        let huge_hit_id =
            ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked(huge_hit.clone())));
        assert_eq!(huge_hit_id.tag(), Tag::Delta);
        mixed_huge_list.push(Expr::Const(huge_hit_id));

        let empty_table = Table::unit();
        let row = Row {
            table: &empty_table,
            i: 0,
            map: &[],
            dec: None,
            exists: None,
        };

        // 1. >1 MiB computed IRI miss against short delta IriInSet must not traverse dvocab.
        let lhs_miss = Expr::Call(
            Func::Builtin(Function::Iri),
            vec![Expr::Lit(Id::UNDEF, Value::Str(huge_miss.clone().into()))],
        );
        let short_in = Expr::in_expr(&ctx, Box::new(lhs_miss.clone()), short_delta_list);
        assert!(matches!(&short_in, Expr::In(_, _, Some(_))));
        let short_not_in = Expr::Not(Box::new(short_in.clone()));
        let before = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        assert_eq!(
            eval(&short_in, &row, &ctx).unwrap().into_id(&ctx),
            Id::from_bool(false)
        );
        assert_eq!(
            eval(&short_not_in, &row, &ctx).unwrap().into_id(&ctx),
            Id::from_bool(true)
        );
        let checks_short = super::super::ctx::CHECKS.with(std::cell::Cell::get) - before;
        assert!(
            checks_short < 128,
            ">1 MiB miss over short delta IriInSet ran {checks_short} checks (linear dvocab scan?)"
        );

        // 2. >1 MiB computed IRI miss (exact same length as `huge_hit`) and hit against an
        //    IriInSet containing BOTH a >1 MiB delta IRI and a short base IRI:
        //    - direct borrowed delta check avoids the 8x (~8.8 MiB) owned decode envelope
        //    - when the optional 1 MiB base key copy is refused by the tight headroom cap,
        //      fallback checks ONLY base constants and never decodes the >1 MiB delta IRI
        //    - never traverses all 2,000 delta entries.
        let base_id = ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked("urn:base:0")));
        assert_eq!(base_id.tag(), Tag::Vocab);
        let mut mixed_base_and_huge = mixed_huge_list.clone();
        mixed_base_and_huge[0] = Expr::Const(base_id);

        let mut tight_ctx = Ctx::new(store.snapshot());
        let huge_miss_in =
            Expr::in_expr(&tight_ctx, Box::new(lhs_miss), mixed_base_and_huge.clone());
        assert!(matches!(&huge_miss_in, Expr::In(_, _, Some(_))));
        let huge_miss_not_in = Expr::Not(Box::new(huge_miss_in.clone()));
        let lhs_hit = Expr::Call(
            Func::Builtin(Function::Iri),
            vec![Expr::Lit(Id::UNDEF, Value::Str(huge_hit.clone().into()))],
        );
        let huge_hit_in = Expr::in_expr(&tight_ctx, Box::new(lhs_hit), mixed_base_and_huge);
        assert!(matches!(&huge_hit_in, Expr::In(_, _, Some(_))));
        let huge_hit_not_in = Expr::Not(Box::new(huge_hit_in.clone()));
        // 512 KiB headroom is below BOTH the 1 MiB base key-copy scratch (forcing base
        // fallback) and the 8x (~8.8 MiB) owned decode envelope for `huge_hit_id`, while
        // easily admitting the short `<urn:base:0>` comparison.
        tight_ctx.mem_limit = tight_ctx.live_bytes().saturating_add(512 << 10);
        let before = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        assert_eq!(
            eval(&huge_miss_in, &row, &tight_ctx)
                .unwrap()
                .into_id(&tight_ctx),
            Id::from_bool(false)
        );
        assert_eq!(
            eval(&huge_miss_not_in, &row, &tight_ctx)
                .unwrap()
                .into_id(&tight_ctx),
            Id::from_bool(true)
        );
        assert_eq!(
            eval(&huge_hit_in, &row, &tight_ctx)
                .unwrap()
                .into_id(&tight_ctx),
            Id::from_bool(true)
        );
        assert_eq!(
            eval(&huge_hit_not_in, &row, &tight_ctx)
                .unwrap()
                .into_id(&tight_ctx),
            Id::from_bool(false)
        );
        assert!(
            !tight_ctx.has_memory_failure(),
            "refused base key-copy scratch must fall back to base-only comparison without latching memory failure"
        );
        let checks_huge = super::super::ctx::CHECKS.with(std::cell::Cell::get) - before;
        assert!(
            checks_huge < 256,
            ">1 MiB probe over huge delta+base IriInSet ran {checks_huge} checks (linear dvocab scan?)"
        );

        // 3. Repeated reifier direct comparison against delta and base reifiers must not scan dvocab.
        let delta_short_id =
            ctx.intern_term(&Term::NamedNode(NamedNode::new_unchecked("urn:delta:0")));
        assert_eq!(delta_short_id.tag(), Tag::Delta);
        let before = super::super::ctx::CHECKS.with(std::cell::Cell::get);
        assert!(!ctx.iri_id_matches_checked(base_id, &huge_miss).unwrap());
        assert!(
            !ctx.iri_id_matches_checked(delta_short_id, &huge_miss)
                .unwrap()
        );
        assert!(!ctx.iri_id_matches_checked(huge_hit_id, &huge_miss).unwrap());
        assert!(ctx.iri_id_matches_checked(huge_hit_id, &huge_hit).unwrap());
        let checks_reifier = super::super::ctx::CHECKS.with(std::cell::Cell::get) - before;
        assert!(
            checks_reifier < 128,
            "iri_id_matches_checked ran {checks_reifier} checks (linear dvocab scan?)"
        );
    }
}
