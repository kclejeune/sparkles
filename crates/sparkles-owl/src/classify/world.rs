//! What individuals make global: the facts of universal roles, the merges that keys
//! give, and the conditional worlds of the classes whose instances reach an individual.
//!
//! A context that derives `{a}` and is not real (see [`super::saturate`]) stands for `a`
//! only in the models where its root has an instance. What it knows beyond `a`'s
//! subsumers then holds of `a` only there (Baader, Brandt and Lutz, *Pushing the EL
//! Envelope*, IJCAI 2005, the reachability condition of rule CR6; Kazakov, Krötzsch and
//! Simančík, *Practical Reasoning with Nominals in the EL Family of Description Logics*,
//! KR 2012). Such a context is a *witness*. When its subsumers are those of `a`, merging
//! it with `a` changes no subsumer, link or loop of any context, since a context's links
//! follow from its subsumers and the successor contexts they share, so a class whose
//! instances reach no witness is classified completely by the global saturation.
//!
//! Every named class whose context reaches a witness through links is classified again
//! in a *world*: a copy-on-write layer over the saturated contexts in which the class has
//! an instance, so that every context it reaches is real there and gives its individuals
//! what it knows. A world keeps only the conclusions that the global state lacks, runs on
//! one thread, and reaches the same fixpoint in any order. Worlds of different classes
//! run in parallel, and only the class's own subsumers are read from its world.
//!
//! A world is the natural place for further assumptions: roadmap item 603's case
//! analysis can saturate a world with a chosen disjunct over the same shared state, and
//! the classes it needs are found by the same closure over links.

use super::data::Value;
use super::index::{BOTTOM, Ex, Halt, Index, Node, Role, TOP};
use super::saturate::{
    CONCLUSION_BYTES, CONTEXT_BYTES, Concl, Contexts, Dynamic, REAL_ROOT, Sink, State, apply,
    flatten, init, init_conjunction,
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::Cell;

/// Reads the state of a context in place: the global one, or a world's copy.
pub trait View {
    /// Calls `f` with the state of `e` and whether it is real in this view, when `e`
    /// has a context.
    fn with(&self, e: Ex, f: &mut dyn FnMut(&State, bool));
    /// The number of contexts.
    fn len(&self) -> usize;
}

/// The global contexts.
pub struct Global<'a>(pub &'a Contexts);

impl View for Global<'_> {
    fn with(&self, e: Ex, f: &mut dyn FnMut(&State, bool)) {
        if let Some(c) = self.0.get(e as usize).and_then(|c| c.get()) {
            let st = c.st.lock();
            if st.init {
                f(&st, st.real);
            }
        }
    }
    fn len(&self) -> usize {
        self.0.len()
    }
}

/// The global contexts with the contexts of conjunctions that the Horn rules created,
/// whose ids lie above the index's (roadmap item 692).
#[derive(Clone, Copy)]
pub struct GlobalAll<'a> {
    pub ctx: &'a Contexts,
    pub dynamic: Option<&'a Dynamic>,
}

impl View for GlobalAll<'_> {
    fn with(&self, e: Ex, f: &mut dyn FnMut(&State, bool)) {
        if (e as usize) < self.ctx.len() {
            Global(self.ctx).with(e, f);
        } else if let Some(d) = self.dynamic
            && d.holds(e)
            && let Some(c) = d.get_ctx(e)
        {
            let st = c.st.lock();
            if st.init {
                f(&st, st.real);
            }
        }
    }
    fn len(&self) -> usize {
        self.ctx.len() + self.dynamic.map_or(0, |d| d.len())
    }
}

/// Maximum number of pre-broadcast grounded `(filler, witness_ctx)` supports kept per
/// global universal fact for incremental EL invalidation (roadmap item 664).
const MAX_UNIVERSAL_SUPPORTS: usize = 4;

/// Polling cadence for cooperative cancellation checks in dependency scans.
const DEP_POLL_STEP: usize = 4096;

/// A global universal fact derived in Phase 2 together with pre-broadcast grounded
/// `(filler, witness_ctx)` supports that held strictly before `fact` was injected.
#[derive(Clone, Debug)]
pub struct UniversalSupport {
    pub fact: Ex,
    pub supports: Vec<(Ex, Ex)>,
}

impl UniversalSupport {
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<UniversalSupport>().saturating_add(
            self.supports
                .capacity()
                .saturating_mul(std::mem::size_of::<(Ex, Ex)>()),
        )
    }
}

#[inline]
fn polled_contains_ex<E>(
    slice: &[Ex],
    target: Ex,
    since_poll: &mut usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    for &item in slice {
        *since_poll = since_poll.saturating_add(1);
        if *since_poll >= DEP_POLL_STEP {
            *since_poll = 0;
            poll()?;
        }
        if item == target {
            return Ok(true);
        }
    }
    Ok(false)
}

#[inline]
fn polled_find_support_index<E>(
    supports: &[UniversalSupport],
    fact: Ex,
    since_poll: &mut usize,
    poll: &mut impl FnMut() -> Result<(), E>,
) -> Result<Option<usize>, E> {
    for (idx, u) in supports.iter().enumerate() {
        *since_poll = since_poll.saturating_add(1);
        if *since_poll >= DEP_POLL_STEP {
            *since_poll = 0;
            poll()?;
        }
        if u.fact == fact {
            return Ok(Some(idx));
        }
    }
    Ok(None)
}

/// Allocation request emitted by [`universal_facts_with_supports_polled`] so mandatory
/// fact-vector growth and optional support storage share one live memory ledger.
pub enum UniversalAlloc<'a> {
    /// Mandatory growth of the returned `facts` vector by `grow` slots while
    /// `supports_bytes` of optional support storage is live. Implementations must admit
    /// `(old_cap + new_cap) * size_of::<Ex>() + supports_bytes`, run
    /// `facts.try_reserve_exact(grow)`, and return `Ok(true)` on success, `Ok(false)`
    /// only when `can_drop_supports` is true and admission failed, or `Err` on fatal
    /// refusal / allocation failure.
    Facts {
        facts: &'a mut Vec<Ex>,
        grow: usize,
        supports_bytes: usize,
        can_drop_supports: bool,
    },
    /// Optional admission of `peak_add` bytes for `supports_out` while `facts_bytes` and
    /// `supports_bytes` are already live. Returns `Ok(true)` when admitted or `Ok(false)`
    /// on refusal so optional tracking can be dropped cleanly.
    Supports {
        facts_bytes: usize,
        supports_bytes: usize,
        peak_add: usize,
    },
}

/// The facts of universal roles that `known` lacks and some real context now gives: a
/// negative `∃u.F` on a universal role u holds everywhere once F has an instance,
/// polling `poll` cooperatively across contexts, rules, and membership checks and
/// pre-admitting every growth of the returned fact buffer via `reserve_facts`.
pub fn universal_facts_polled<E>(
    ix: &Index,
    view: &dyn View,
    known: &[Ex],
    poll: &mut impl FnMut() -> Result<(), E>,
    reserve_facts: &mut impl FnMut(&mut Vec<Ex>, usize) -> Result<(), E>,
) -> Result<Vec<Ex>, E> {
    let mut out: Vec<Ex> = Vec::new();
    if ix.universal.is_empty() {
        return Ok(out);
    }
    let mut since_poll = 0usize;
    let mut stop_err: Option<E> = None;
    for e in 0..view.len() as Ex {
        since_poll = since_poll.saturating_add(1);
        if since_poll >= DEP_POLL_STEP {
            since_poll = 0;
            poll()?;
        }
        view.with(e, &mut |st, real| {
            if !real || stop_err.is_some() {
                return;
            }
            for &(f, x) in &ix.universal {
                since_poll = since_poll.saturating_add(1);
                if since_poll >= DEP_POLL_STEP {
                    since_poll = 0;
                    if let Err(err) = poll() {
                        stop_err = Some(err);
                        return;
                    }
                }
                #[cfg(test)]
                super::el_test_hooks::scan_progress(super::el_test_hooks::ScanKind::Universal);
                if !st.subs.contains(&f) {
                    continue;
                }
                match polled_contains_ex(known, x, &mut since_poll, poll) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(err) => {
                        stop_err = Some(err);
                        return;
                    }
                }
                match polled_contains_ex(&out, x, &mut since_poll, poll) {
                    Ok(true) => continue,
                    Ok(false) => {
                        if out.len() == out.capacity() {
                            let grow = out.capacity().max(4);
                            if let Err(err) = reserve_facts(&mut out, grow) {
                                stop_err = Some(err);
                                return;
                            }
                        }
                        out.push(x);
                    }
                    Err(err) => {
                        stop_err = Some(err);
                        return;
                    }
                }
            }
        });
        if let Some(err) = stop_err {
            return Err(err);
        }
    }
    out.sort_unstable();
    #[cfg(test)]
    super::el_test_hooks::scan_completed(super::el_test_hooks::ScanKind::Universal);
    Ok(out)
}

/// Return payload for [`universal_facts_with_supports_polled`]: mandatory universal
/// facts paired with optional pre-admitted support witnesses and their tracked byte cost.
pub type UniversalFactsTracked = (Vec<Ex>, Option<(Vec<UniversalSupport>, usize)>);

/// Like [`universal_facts_polled`], recording up to [`MAX_UNIVERSAL_SUPPORTS`]
/// pre-broadcast `(filler, witness_ctx)` pairs per newly derived universal fact when
/// `admit` admits both mandatory fact-buffer growth and optional support storage
/// (including vector reallocation overlap) before each allocation.
///
/// If optional support admission is refused, or if mandatory fact-buffer growth needs
/// the headroom held by optional supports, optional support tracking is dropped cleanly
/// (`None` in the second tuple element) while mandatory universal facts are still
/// admitted and returned in full.
pub fn universal_facts_with_supports_polled<E>(
    ix: &Index,
    view: &dyn View,
    known: &[Ex],
    poll: &mut impl FnMut() -> Result<(), E>,
    admit: &mut impl FnMut(UniversalAlloc<'_>) -> Result<bool, E>,
) -> Result<UniversalFactsTracked, E> {
    let mut facts: Vec<Ex> = Vec::new();
    let mut supports_out: Vec<UniversalSupport> = Vec::new();
    let mut tracking = true;
    let mut admitted_bytes = 0usize;
    if ix.universal.is_empty() {
        return Ok((facts, Some((supports_out, 0))));
    }
    let mut since_poll = 0usize;
    let mut stop_err: Option<E> = None;
    for e in 0..view.len() as Ex {
        since_poll = since_poll.saturating_add(1);
        if since_poll >= DEP_POLL_STEP {
            since_poll = 0;
            poll()?;
        }
        view.with(e, &mut |st, real| {
            if !real || stop_err.is_some() {
                return;
            }
            for &(f, x) in &ix.universal {
                since_poll = since_poll.saturating_add(1);
                if since_poll >= DEP_POLL_STEP {
                    since_poll = 0;
                    if let Err(err) = poll() {
                        stop_err = Some(err);
                        return;
                    }
                }
                #[cfg(test)]
                super::el_test_hooks::scan_progress(super::el_test_hooks::ScanKind::Universal);
                if !st.subs.contains(&f) {
                    continue;
                }
                match polled_contains_ex(known, x, &mut since_poll, poll) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(err) => {
                        stop_err = Some(err);
                        return;
                    }
                }
                match polled_contains_ex(&facts, x, &mut since_poll, poll) {
                    Ok(true) => {}
                    Ok(false) => {
                        if facts.len() == facts.capacity() {
                            let grow = facts.capacity().max(4);
                            let can_drop_supports = tracking && admitted_bytes > 0;
                            match admit(UniversalAlloc::Facts {
                                facts: &mut facts,
                                grow,
                                supports_bytes: if tracking { admitted_bytes } else { 0 },
                                can_drop_supports,
                            }) {
                                Ok(true) => {}
                                Ok(false) => {
                                    supports_out = Vec::new();
                                    tracking = false;
                                    admitted_bytes = 0;
                                    match admit(UniversalAlloc::Facts {
                                        facts: &mut facts,
                                        grow,
                                        supports_bytes: 0,
                                        can_drop_supports: false,
                                    }) {
                                        Ok(true) => {}
                                        Ok(false) => return,
                                        Err(err) => {
                                            stop_err = Some(err);
                                            return;
                                        }
                                    }
                                }
                                Err(err) => {
                                    stop_err = Some(err);
                                    return;
                                }
                            }
                        }
                        facts.push(x);
                    }
                    Err(err) => {
                        stop_err = Some(err);
                        return;
                    }
                }
                if !tracking {
                    continue;
                }
                let found_idx =
                    match polled_find_support_index(&supports_out, x, &mut since_poll, poll) {
                        Ok(idx) => idx,
                        Err(err) => {
                            stop_err = Some(err);
                            return;
                        }
                    };
                if let Some(idx) = found_idx {
                    let entry = &mut supports_out[idx];
                    if entry.supports.len() < MAX_UNIVERSAL_SUPPORTS
                        && !entry.supports.contains(&(f, e))
                    {
                        entry.supports.push((f, e));
                    }
                } else {
                    let old_cap = supports_out.capacity();
                    let vec_grow = if supports_out.len() == old_cap {
                        old_cap.max(4)
                    } else {
                        0
                    };
                    let elem = std::mem::size_of::<UniversalSupport>();
                    let sup_buf =
                        MAX_UNIVERSAL_SUPPORTS.saturating_mul(std::mem::size_of::<(Ex, Ex)>());
                    let retained_add = vec_grow.saturating_mul(elem).saturating_add(sup_buf);
                    // During `try_reserve_exact(vec_grow)`, the old and new buffers overlap.
                    let peak_add = if vec_grow > 0 {
                        old_cap
                            .saturating_add(vec_grow)
                            .saturating_mul(elem)
                            .saturating_add(sup_buf)
                    } else {
                        sup_buf
                    };
                    let facts_bytes = facts.capacity().saturating_mul(std::mem::size_of::<Ex>());
                    match admit(UniversalAlloc::Supports {
                        facts_bytes,
                        supports_bytes: admitted_bytes,
                        peak_add,
                    }) {
                        Ok(true) => {}
                        Ok(false) => {
                            supports_out = Vec::new();
                            tracking = false;
                            admitted_bytes = 0;
                            continue;
                        }
                        Err(err) => {
                            stop_err = Some(err);
                            return;
                        }
                    }
                    if vec_grow > 0 && supports_out.try_reserve_exact(vec_grow).is_err() {
                        supports_out = Vec::new();
                        tracking = false;
                        admitted_bytes = 0;
                        continue;
                    }
                    let mut supports = Vec::new();
                    if supports.try_reserve_exact(MAX_UNIVERSAL_SUPPORTS).is_err() {
                        supports_out = Vec::new();
                        tracking = false;
                        admitted_bytes = 0;
                        continue;
                    }
                    supports.push((f, e));
                    supports_out.push(UniversalSupport { fact: x, supports });
                    admitted_bytes = admitted_bytes.saturating_add(retained_add);
                }
            }
        });
        if let Some(err) = stop_err {
            return Err(err);
        }
    }
    facts.sort_unstable();
    #[cfg(test)]
    super::el_test_hooks::scan_completed(super::el_test_hooks::ScanKind::Universal);
    if tracking {
        supports_out.sort_unstable_by_key(|u| u.fact);
        let actual_bytes = supports_out
            .capacity()
            .saturating_mul(std::mem::size_of::<UniversalSupport>())
            .saturating_add(
                supports_out
                    .iter()
                    .map(|u| {
                        u.supports
                            .capacity()
                            .saturating_mul(std::mem::size_of::<(Ex, Ex)>())
                    })
                    .sum::<usize>(),
            );
        Ok((
            facts,
            Some((supports_out, actual_bytes.max(admitted_bytes))),
        ))
    } else {
        Ok((facts, None))
    }
}

/// Reports live changes. An installed named-domain table gives its worlds direct
/// access to the ledger so unwinding can retire ownership without polling.
#[derive(Clone, Copy)]
enum Reporter<'a> {
    Callback(&'a (dyn Fn(isize) -> bool + Sync)),
    NamedDomain(&'a super::WorldBudget<'a>),
}

impl Reporter<'_> {
    fn tell(self, delta: isize) -> bool {
        self.tell_owned(delta, || {})
    }

    /// `own` records the posted delta using only infallible assignments.
    fn tell_owned(self, delta: isize, own: impl FnOnce()) -> bool {
        match self {
            Self::Callback(bound) => {
                own();
                bound(delta)
            }
            Self::NamedDomain(budget) => {
                let previous = budget.post(delta);
                own();
                #[cfg(test)]
                super::world_retirement_mixed_tests::world_posted(budget, delta, previous);
                budget.check_post(delta, previous)
                    && budget.halt.load(std::sync::atomic::Ordering::Relaxed) == 0
            }
        }
    }

    fn retire(self, delta: isize) {
        match self {
            Self::Callback(bound) => {
                bound(-delta);
            }
            Self::NamedDomain(budget) => budget.retire(delta),
        }
    }
}

/// The pairs of named individuals made equal by keys. All vector capacities remain
/// admitted until their owners die; only the returned pair owner outlives this call.
pub struct KeyMerges<'a> {
    pairs: KeyStorage<'a, (Ex, Ex)>,
}
impl KeyMerges<'_> {
    /// Take ownership of the already-admitted pair storage together with its exact
    /// admitted byte capacity without copying. The caller must transfer that debit into
    /// its own live ledger before `self` drops and retires the `KeyStorage` debit.
    pub fn into_vec(mut self) -> (Vec<(Ex, Ex)>, usize) {
        let bytes = self.pairs._scratch.bytes;
        let rows = std::mem::take(&mut self.pairs.rows);
        (rows, bytes)
    }
}
impl std::ops::Deref for KeyMerges<'_> {
    type Target = [(Ex, Ex)];
    fn deref(&self) -> &Self::Target {
        &self.pairs.rows
    }
}
struct Scratch<'a> {
    reporter: Reporter<'a>,
    bytes: usize,
}
impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.reporter.retire(self.bytes as isize);
        }
    }
}
#[cfg(test)]
thread_local! { pub(super) static KEY_ADMITTING: Cell<bool> = const { Cell::new(false) }; }

/// A key-local vector with an exact requested capacity. Its rows drop before its
/// reservation, including on an early error. Numeric Value clones share payloads
/// already covered by the existing numeric ledger.
struct KeyStorage<'a, T> {
    rows: Vec<T>,
    _scratch: Scratch<'a>,
}
impl<'a, T> KeyStorage<'a, T> {
    fn new(count: usize, reporter: Reporter<'a>) -> Result<Self, Halt> {
        Self::with_payload(count, 0, reporter)
    }
    fn with_payload(count: usize, payload: usize, reporter: Reporter<'a>) -> Result<Self, Halt> {
        Self::with_live(count, payload, 0, reporter)
    }
    fn with_live(
        count: usize,
        payload: usize,
        live: usize,
        reporter: Reporter<'a>,
    ) -> Result<Self, Halt> {
        let bytes = count
            .checked_mul(std::mem::size_of::<T>())
            .and_then(|bytes| bytes.checked_add(payload))
            .filter(|&bytes| bytes <= isize::MAX as usize)
            .ok_or(Halt::Memory(usize::MAX))?;
        live.checked_add(bytes)
            .filter(|&total| total <= isize::MAX as usize)
            .ok_or(Halt::Memory(usize::MAX))?;
        let mut scratch = Scratch { reporter, bytes: 0 };
        if bytes > 0 {
            #[cfg(test)]
            KEY_ADMITTING.with(|p| p.set(true));
            let accepted = reporter.tell_owned(bytes as isize, || scratch.bytes = bytes);
            #[cfg(test)]
            KEY_ADMITTING.with(|p| p.set(false));
            if !accepted {
                return Err(Halt::Stopped);
            }
        }
        let mut rows = Vec::new();
        rows.try_reserve_exact(count)
            .map_err(|_| Halt::Memory(usize::MAX))?;
        // The bound concerns owned requested capacity, not allocator rounding/RSS.
        // Refuse an allocator-provided larger capacity rather than use it uncharged.
        if rows.capacity() != count {
            return Err(Halt::Memory(usize::MAX));
        }
        Ok(Self {
            rows,
            _scratch: scratch,
        })
    }
    fn push(&mut self, row: T) -> Result<(), Halt> {
        if self.rows.len() == self.rows.capacity() {
            // A changing view cannot make a counted owner grow without admission.
            return Err(Halt::Memory(usize::MAX));
        }
        self.rows.push(row);
        Ok(())
    }
}
/// Strings clone their bytes; numeric Arc payloads and fixed values do not.
fn key_value_copy_bytes(value: &Value) -> Result<usize, Halt> {
    match value {
        Value::Str(s) | Value::Uri(s) | Value::Hex(s) | Value::Base64(s) | Value::Xml(s) => {
            Ok(s.len())
        }
        Value::Lang(s, language) => s
            .len()
            .checked_add(language.len())
            .ok_or(Halt::Memory(usize::MAX)),
        Value::Num(_) | Value::Time(..) => Ok(0),
    }
}
fn key_live(bytes: &[usize]) -> Result<usize, Halt> {
    bytes
        .iter()
        .try_fold(0usize, |held, &n| held.checked_add(n))
        .filter(|&total| total <= isize::MAX as usize)
        .ok_or(Halt::Memory(usize::MAX))
}
fn key_poll(bound: &(dyn Fn(isize) -> bool + Sync)) -> Result<(), Halt> {
    if bound(0) { Ok(()) } else { Err(Halt::Stopped) }
}
fn key_add(count: &mut usize, more: usize) -> Result<(), Halt> {
    *count = count.checked_add(more).ok_or(Halt::Memory(usize::MAX))?;
    Ok(())
}
fn key_member(ix: &Index, view: &dyn View, individual: Ex, class: Ex) -> bool {
    let mut member = false;
    view.with(individual, &mut |st, real| {
        member = real && !st.bottom && ix.named_nominal(individual) && st.subs.contains(&class);
    });
    member
}
fn key_member_count(
    ix: &Index,
    view: &dyn View,
    class: Ex,
    bound: &(dyn Fn(isize) -> bool + Sync),
) -> Result<usize, Halt> {
    let mut count = 0;
    for &individual in &ix.nominals {
        key_poll(bound)?;
        if key_member(ix, view, individual, class) {
            key_add(&mut count, 1)?;
        }
    }
    Ok(count)
}
/// The named individuals that the context `e` stands for. A key binds named individuals
/// alone, so an anonymous one is not among them (roadmap item 1281).
fn key_aliases<'s>(ix: &'s Index, e: Ex, st: &'s State) -> impl Iterator<Item = Ex> + use<'s> {
    ix.named_nominal(e)
        .then_some(e)
        .into_iter()
        .chain(st.noms().iter().copied().filter(|&n| ix.named_nominal(n)))
}

/// No callback enters another View: Global holds a context mutex during with().
/// `members` must be sorted ascending.
fn key_sources(
    ix: &Index,
    view: &dyn View,
    members: &[Ex],
    bound: &(dyn Fn(isize) -> bool + Sync),
    mut emit: impl FnMut((Ex, Ex)) -> Result<(), Halt>,
) -> Result<(), Halt> {
    for e in 0..view.len() as Ex {
        key_poll(bound)?;
        let mut status = Ok(());
        view.with(e, &mut |st, real| {
            if !real {
                return;
            }
            for alias in key_aliases(ix, e, st) {
                status = key_poll(bound);
                if status.is_err() {
                    break;
                }
                if members.binary_search(&alias).is_ok() {
                    status = emit((e, alias));
                    if status.is_err() {
                        break;
                    }
                }
            }
        });
        status?;
    }
    Ok(())
}
fn source_aliases(sources: &[(Ex, Ex)], e: Ex) -> &[(Ex, Ex)] {
    let lo = sources.partition_point(|&(context, _)| context < e);
    let hi = sources[lo..].partition_point(|&(context, _)| context == e) + lo;
    &sources[lo..hi]
}
fn key_records(
    ix: &Index,
    view: &dyn View,
    key: &super::index::Key,
    sources: &[(Ex, Ex)],
    bound: &(dyn Fn(isize) -> bool + Sync),
    mut object: impl FnMut((Ex, Role, Ex)) -> Result<(), Halt>,
    mut data: impl FnMut(Ex, Role, &Value) -> Result<(), Halt>,
) -> Result<(), Halt> {
    let object_role = |r| {
        key.objects
            .iter()
            .any(|&p| !ix.is_universal(p) && ix.roles.sub(r, p))
    };
    let data_role = |r| {
        key.data
            .iter()
            .any(|&p| !ix.is_universal(p) && ix.roles.sub(r, p))
    };
    for e in 0..view.len() as Ex {
        key_poll(bound)?;
        let mut status = Ok(());
        view.with(e, &mut |st, real| {
            status = (|| {
                for (role, srcs) in &st.back {
                    key_poll(bound)?;
                    if !object_role(*role) {
                        continue;
                    }
                    for src in &srcs.list {
                        key_poll(bound)?;
                        for &(_, individual) in source_aliases(sources, *src) {
                            // A shared named target need not belong to the key class,
                            // and its context need not be real.
                            for target in key_aliases(ix, e, st) {
                                key_poll(bound)?;
                                object((individual, *role, target))?;
                            }
                        }
                    }
                }
                if !real {
                    return Ok(());
                }
                for &(_, individual) in source_aliases(sources, e) {
                    for &sub in &st.subs {
                        key_poll(bound)?;
                        let head = ix.head(sub);
                        if let Node::DataSome(role, _) = head.node
                            && data_role(role)
                            && let Some(value) = ix.vals[head.succ as usize].single()
                        {
                            data(individual, role, value)?;
                        }
                    }
                    if let Some(extra) = &st.extra {
                        for group in &extra.groups {
                            key_poll(bound)?;
                            if let Some(value) = group.val.single() {
                                for &role in &group.roles {
                                    key_poll(bound)?;
                                    if data_role(role) {
                                        data(individual, role, value)?;
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(())
            })();
        });
        status?;
    }
    Ok(())
}

/// Exact causal dependency record for a pair `(a, b)` of named individuals merged by a
/// key in global Phase 2 (roadmap item 664).
#[derive(Clone, Debug)]
pub struct KeyMergeDep {
    pub key: super::index::Key,
    pub a: Ex,
    pub b: Ex,
    /// Contexts that must stay kept and `still_real` (`a`, `b`, and every `src_a`/`src_b`).
    pub real_deps: Vec<Ex>,
    /// Contexts that must stay kept (every `t_a`/`t_b` object-property target context).
    pub ctx_deps: Vec<Ex>,
}

impl KeyMergeDep {
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<KeyMergeDep>()
            .saturating_add(
                self.key
                    .bytes()
                    .saturating_sub(std::mem::size_of::<super::index::Key>()),
            )
            .saturating_add(
                self.real_deps
                    .capacity()
                    .saturating_add(self.ctx_deps.capacity())
                    .saturating_mul(std::mem::size_of::<Ex>()),
            )
    }
}

/// Whether `e` is a named individual or stands for one in `st`, polling cooperatively.
pub fn has_named_alias_polled<E>(
    ix: &Index,
    e: Ex,
    st: &State,
    poll_step: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    if ix.named_nominal(e) {
        return Ok(true);
    }
    for &n in st.noms() {
        poll_step(1)?;
        if ix.named_nominal(n) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether context `e` (with state `st`) can contribute a member, source, object target,
/// or data value to `key`, polling `poll_step` cooperatively inside all nested loops.
pub fn context_touches_key_polled<E>(
    ix: &Index,
    e: Ex,
    st: &State,
    key: &super::index::Key,
    poll_step: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    if !has_named_alias_polled(ix, e, st, poll_step)? {
        #[cfg(test)]
        super::el_test_hooks::scan_completed(super::el_test_hooks::ScanKind::KeyTouch);
        return Ok(false);
    }
    if st.subs.contains(&key.class) {
        #[cfg(test)]
        super::el_test_hooks::scan_completed(super::el_test_hooks::ScanKind::KeyTouch);
        return Ok(true);
    }
    for (role, _) in &st.back {
        poll_step(1)?;
        for &op in &key.objects {
            poll_step(1)?;
            #[cfg(test)]
            super::el_test_hooks::scan_progress(super::el_test_hooks::ScanKind::KeyTouch);
            if !ix.is_universal(op) && ix.roles.sub(*role, op) {
                #[cfg(test)]
                super::el_test_hooks::scan_completed(super::el_test_hooks::ScanKind::KeyTouch);
                return Ok(true);
            }
        }
    }
    if !key.data.is_empty() {
        for &sub in &st.subs {
            poll_step(1)?;
            #[cfg(test)]
            super::el_test_hooks::scan_progress(super::el_test_hooks::ScanKind::KeyTouch);
            if let Node::DataSome(role, _) = ix.head(sub).node {
                for &dp in &key.data {
                    poll_step(1)?;
                    #[cfg(test)]
                    super::el_test_hooks::scan_progress(super::el_test_hooks::ScanKind::KeyTouch);
                    if !ix.is_universal(dp) && ix.roles.sub(role, dp) {
                        #[cfg(test)]
                        super::el_test_hooks::scan_completed(
                            super::el_test_hooks::ScanKind::KeyTouch,
                        );
                        return Ok(true);
                    }
                }
            }
        }
        if let Some(extra) = &st.extra {
            for group in &extra.groups {
                poll_step(1)?;
                for &r in &group.roles {
                    poll_step(1)?;
                    for &dp in &key.data {
                        poll_step(1)?;
                        #[cfg(test)]
                        super::el_test_hooks::scan_progress(
                            super::el_test_hooks::ScanKind::KeyTouch,
                        );
                        if !ix.is_universal(dp) && ix.roles.sub(r, dp) {
                            #[cfg(test)]
                            super::el_test_hooks::scan_completed(
                                super::el_test_hooks::ScanKind::KeyTouch,
                            );
                            return Ok(true);
                        }
                    }
                }
            }
        }
    }
    #[cfg(test)]
    super::el_test_hooks::scan_completed(super::el_test_hooks::ScanKind::KeyTouch);
    Ok(false)
}

/// Replays retained non-`FINE` datatype-checker evaluations from a reused conditional
/// world into the new index's sticky vector while polling `poll_step` cooperatively.
pub fn replay_world_dt_sticky_polled<E>(
    ix: &Index,
    sticky_rows: &[(u32, u8)],
    poll_step: &mut impl FnMut(usize) -> Result<(), E>,
) -> Result<(), E> {
    super::dt_sat::replay_sticky_polled(ix, sticky_rows, DEP_POLL_STEP, poll_step)
}

pub fn key_merges<'a>(
    ix: &Index,
    view: &dyn View,
    bound: &'a (dyn Fn(isize) -> bool + Sync),
) -> Result<KeyMerges<'a>, Halt> {
    key_merges_reported(ix, view, Reporter::Callback(bound))
}

/// Like [`key_merges`], passing `budget` so selective HasKey postings can be admitted
/// non-fatally via [`super::WorldBudget::try_admit_posting`] instead of falling back to
/// dense matching.
pub(super) fn key_merges_with_budget<'a>(
    ix: &Index,
    view: &dyn View,
    bound: &'a (dyn Fn(isize) -> bool + Sync),
    budget: &super::WorldBudget<'a>,
) -> Result<KeyMerges<'a>, Halt> {
    key_merges_reported_with_budget(ix, view, Reporter::Callback(bound), Some(budget), false)
}

/// Return payload for [`key_merges_with_deps`]: mandatory key merges paired with
/// optional pre-admitted dependency witnesses and their tracked byte cost.
pub(super) type KeyMergesTracked<'a> = (KeyMerges<'a>, Option<(Vec<KeyMergeDep>, usize)>);

/// Control signal returned by `key_matches` and `key_matches_with_deps` verifier callbacks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EmitControl {
    /// Pair did not satisfy all key properties.
    NoMatch,
    /// Pair matched and was emitted (or already seen); unite endpoints in the forest DSU.
    Matched,
    /// `KeyMergeDep` admission hit the budget while an optional posting index was live;
    /// drop the posting index and retry this key on the dense member-pair path before
    /// ever clearing `KeyMergeDep` tracking.
    RetryWithoutPosting,
}

/// Like [`key_merges`], also returning one grounded [`KeyMergeDep`] for each distinct
/// merged pair `(a, b)` when `budget` admits the optional dependency storage.
///
/// Optional dependency storage (deduplication set, per-key scratch, and `KeyMergeDep`
/// records) is pre-admitted non-fatally through `budget.try_admit_optional` before
/// allocating. On refusal, optional tracking drops cleanly (`None`) while mandatory
/// `KeyMerges` still complete within budget.
pub(super) fn key_merges_with_deps<'a>(
    ix: &Index,
    view: &dyn View,
    bound: &'a (dyn Fn(isize) -> bool + Sync),
    budget: &super::WorldBudget<'a>,
) -> Result<KeyMergesTracked<'a>, Halt> {
    let reporter = Reporter::Callback(bound);
    let mut found = 0;
    for key in &ix.keys {
        key_matches(ix, view, key, 0, reporter, Some(budget), false, |_| {
            key_add(&mut found, 1)
        })?;
    }
    let mut pairs = KeyStorage::new(found, reporter)?;
    let live = pairs._scratch.bytes;
    let mut tracking = true;
    // Declare each debit guard BEFORE the heap container it covers so reverse local drop
    // order always frees the buffer before retiring its ledger charge.
    let mut deps_debit = super::OptionalDebit::new(budget, 0);
    let mut deps: Vec<KeyMergeDep> = Vec::new();
    let mut seen_debit = super::OptionalDebit::new(budget, 0);
    let mut seen_pairs: FxHashSet<(Ex, Ex)> = FxHashSet::default();
    if found > 0 {
        let seen_bound =
            super::dl_clause::hash_table_grow_bound(0, 0, found, std::mem::size_of::<(Ex, Ex)>())
                .unwrap_or(usize::MAX);
        match budget.try_admit_optional(seen_bound) {
            super::OptionalAdmit::Accepted => {
                seen_debit.add(seen_bound);
            }
            super::OptionalAdmit::Refused => {
                tracking = false;
            }
            super::OptionalAdmit::Stopped => return Err(Halt::Stopped),
        }
    }
    for key in &ix.keys {
        if !tracking {
            key_matches(ix, view, key, live, reporter, Some(budget), false, |pair| {
                pairs.push(pair)
            })?;
            continue;
        }
        let scratch_real_cap = 2usize
            .saturating_add(key.objects.len().saturating_mul(2))
            .saturating_add(key.data.len().saturating_mul(2));
        let scratch_ctx_cap = key.objects.len().saturating_mul(2);
        let scratch_bytes = scratch_real_cap
            .saturating_add(scratch_ctx_cap)
            .saturating_mul(std::mem::size_of::<Ex>());
        let mut scratch_debit = super::OptionalDebit::new(budget, 0);
        match budget.try_admit_optional(scratch_bytes) {
            super::OptionalAdmit::Accepted => {
                scratch_debit.add(scratch_bytes);
            }
            super::OptionalAdmit::Refused => {
                deps = Vec::new();
                deps_debit.retire_now();
                seen_pairs = FxHashSet::default();
                seen_debit.retire_now();
                tracking = false;
                key_matches(ix, view, key, live, reporter, Some(budget), false, |pair| {
                    pairs.push(pair)
                })?;
                continue;
            }
            super::OptionalAdmit::Stopped => return Err(Halt::Stopped),
        }
        let mut scratch_real: Vec<Ex> = Vec::new();
        let mut scratch_ctx: Vec<Ex> = Vec::new();
        if scratch_real.try_reserve_exact(scratch_real_cap).is_err()
            || scratch_ctx.try_reserve_exact(scratch_ctx_cap).is_err()
        {
            drop(scratch_real);
            drop(scratch_ctx);
            scratch_debit.retire_now();
            deps = Vec::new();
            deps_debit.retire_now();
            seen_pairs = FxHashSet::default();
            seen_debit.retire_now();
            tracking = false;
            key_matches(ix, view, key, live, reporter, Some(budget), false, |pair| {
                pairs.push(pair)
            })?;
            continue;
        }
        let pairs_mark = pairs.rows.len();
        let deps_mark = deps.len();
        let mut allow_posting = true;
        loop {
            let posting_budget = if allow_posting { Some(budget) } else { None };
            let completed = key_matches_with_deps(
                ix,
                view,
                key,
                live,
                reporter,
                posting_budget,
                false,
                &mut scratch_real,
                &mut scratch_ctx,
                |a, b, real_slice, ctx_slice, posting_live| {
                    if !tracking || seen_pairs.contains(&(a, b)) {
                        pairs.push((a, b))?;
                        return Ok(EmitControl::Matched);
                    }
                    let old_cap = deps.capacity();
                    let vec_grow = if deps.len() == old_cap {
                        old_cap.max(4).min(found.saturating_sub(deps.len()).max(1))
                    } else {
                        0
                    };
                    let elem = std::mem::size_of::<KeyMergeDep>();
                    let key_payload = key
                        .objects
                        .len()
                        .saturating_add(key.data.len())
                        .saturating_mul(std::mem::size_of::<Role>());
                    let dep_payload = real_slice
                        .len()
                        .saturating_add(ctx_slice.len())
                        .saturating_mul(std::mem::size_of::<Ex>());
                    let retained_delta = vec_grow
                        .saturating_mul(elem)
                        .saturating_add(key_payload)
                        .saturating_add(dep_payload);
                    // When reallocating `deps`, both old and new buffers are live simultaneously.
                    let overlap_old = if vec_grow > 0 {
                        old_cap.saturating_mul(elem)
                    } else {
                        0
                    };
                    let peak_delta = retained_delta.saturating_add(overlap_old);
                    let mut step_debit = super::OptionalDebit::new(budget, 0);
                    match budget.try_admit_optional(peak_delta) {
                        super::OptionalAdmit::Accepted => {
                            step_debit.add(peak_delta);
                        }
                        super::OptionalAdmit::Refused => {
                            if posting_live {
                                #[cfg(test)]
                                key_match_test_hooks::record_dep_retry_without_posting();
                                return Ok(EmitControl::RetryWithoutPosting);
                            }
                            pairs.push((a, b))?;
                            deps = Vec::new();
                            deps_debit.retire_now();
                            seen_pairs = FxHashSet::default();
                            seen_debit.retire_now();
                            tracking = false;
                            return Ok(EmitControl::Matched);
                        }
                        super::OptionalAdmit::Stopped => return Err(Halt::Stopped),
                    }
                    if vec_grow > 0 && deps.try_reserve_exact(vec_grow).is_err() {
                        step_debit.retire_now();
                        if posting_live {
                            #[cfg(test)]
                            key_match_test_hooks::record_dep_retry_without_posting();
                            return Ok(EmitControl::RetryWithoutPosting);
                        }
                        pairs.push((a, b))?;
                        deps = Vec::new();
                        deps_debit.retire_now();
                        seen_pairs = FxHashSet::default();
                        seen_debit.retire_now();
                        tracking = false;
                        return Ok(EmitControl::Matched);
                    }
                    // Reallocation succeeded and freed the old `deps` backing buffer; retire
                    // the transient overlap and commit the retained vector-capacity charge
                    // into `deps_debit` immediately so a later per-record allocation failure
                    // cannot retire the charge for `deps`'s live retained capacity.
                    let vec_retained = vec_grow.saturating_mul(elem);
                    if overlap_old > 0 || vec_retained > 0 {
                        let total = step_debit.disarm();
                        if overlap_old > 0
                            && let Ok(ov) = isize::try_from(overlap_old)
                        {
                            budget.retire(ov);
                        }
                        if vec_retained > 0 {
                            deps_debit.add(vec_retained);
                        }
                        let rem = total
                            .saturating_sub(overlap_old)
                            .saturating_sub(vec_retained);
                        step_debit.add(rem);
                    }
                    let mut objects = Vec::new();
                    let mut data = Vec::new();
                    let mut real_deps = Vec::new();
                    let mut ctx_deps = Vec::new();
                    if objects.try_reserve_exact(key.objects.len()).is_err()
                        || data.try_reserve_exact(key.data.len()).is_err()
                        || real_deps.try_reserve_exact(real_slice.len()).is_err()
                        || ctx_deps.try_reserve_exact(ctx_slice.len()).is_err()
                    {
                        drop(objects);
                        drop(data);
                        drop(real_deps);
                        drop(ctx_deps);
                        step_debit.retire_now();
                        if posting_live {
                            #[cfg(test)]
                            key_match_test_hooks::record_dep_retry_without_posting();
                            return Ok(EmitControl::RetryWithoutPosting);
                        }
                        pairs.push((a, b))?;
                        deps = Vec::new();
                        deps_debit.retire_now();
                        seen_pairs = FxHashSet::default();
                        seen_debit.retire_now();
                        tracking = false;
                        return Ok(EmitControl::Matched);
                    }
                    pairs.push((a, b))?;
                    seen_pairs.insert((a, b));
                    objects.extend_from_slice(&key.objects);
                    data.extend_from_slice(&key.data);
                    real_deps.extend_from_slice(real_slice);
                    ctx_deps.extend_from_slice(ctx_slice);
                    deps.push(KeyMergeDep {
                        key: super::index::Key {
                            class: key.class,
                            objects,
                            data,
                        },
                        a,
                        b,
                        real_deps,
                        ctx_deps,
                    });
                    deps_debit.add(step_debit.disarm());
                    Ok(EmitControl::Matched)
                },
            )?;
            if completed {
                break;
            }
            // Optional posting was dropped; roll back this key's partial pair/dep
            // additions and retry without posting so `KeyMergeDep` gets full headroom.
            // Rebuild `seen_pairs` from surviving `deps` via `clear()` so rollback leaves
            // no hashbrown tombstones that could trigger an unmetered rehash on retry.
            pairs.rows.truncate(pairs_mark);
            for d in deps.drain(deps_mark..) {
                let freed_payload = d.bytes().saturating_sub(std::mem::size_of::<KeyMergeDep>());
                drop(d);
                deps_debit.retire_partial(freed_payload);
            }
            seen_pairs.clear();
            for d in &deps {
                seen_pairs.insert((d.a, d.b));
            }
            allow_posting = false;
        }
        drop(scratch_real);
        drop(scratch_ctx);
        scratch_debit.retire_now();
    }
    drop(seen_pairs);
    seen_debit.retire_now();
    pairs.rows.sort_unstable();
    pairs.rows.dedup();
    if tracking {
        deps.sort_unstable_by_key(|d| (d.a, d.b));
        let retained_bytes = deps
            .capacity()
            .saturating_mul(std::mem::size_of::<KeyMergeDep>())
            .saturating_add(
                deps.iter()
                    .map(|d| d.bytes().saturating_sub(std::mem::size_of::<KeyMergeDep>()))
                    .sum::<usize>(),
            );
        drop(deps_debit);
        Ok((KeyMerges { pairs }, Some((deps, retained_bytes))))
    } else {
        drop(deps_debit);
        Ok((KeyMerges { pairs }, None))
    }
}

fn key_records_with_ctx(
    ix: &Index,
    view: &dyn View,
    key: &super::index::Key,
    sources: &[(Ex, Ex)],
    bound: &(dyn Fn(isize) -> bool + Sync),
    mut object: impl FnMut((Ex, Role, Ex, Ex, Ex)) -> Result<(), Halt>,
    mut data: impl FnMut(Ex, Role, &Value, Ex) -> Result<(), Halt>,
) -> Result<(), Halt> {
    let object_role = |r| {
        key.objects
            .iter()
            .any(|&p| !ix.is_universal(p) && ix.roles.sub(r, p))
    };
    let data_role = |r| {
        key.data
            .iter()
            .any(|&p| !ix.is_universal(p) && ix.roles.sub(r, p))
    };
    for e in 0..view.len() as Ex {
        key_poll(bound)?;
        let mut status = Ok(());
        view.with(e, &mut |st, real| {
            status = (|| {
                for (role, srcs) in &st.back {
                    key_poll(bound)?;
                    if !object_role(*role) {
                        continue;
                    }
                    for src in &srcs.list {
                        key_poll(bound)?;
                        for &(_, individual) in source_aliases(sources, *src) {
                            for target in key_aliases(ix, e, st) {
                                key_poll(bound)?;
                                object((individual, *role, target, *src, e))?;
                            }
                        }
                    }
                }
                if !real {
                    return Ok(());
                }
                for &(_, individual) in source_aliases(sources, e) {
                    for &sub in &st.subs {
                        key_poll(bound)?;
                        let head = ix.head(sub);
                        if let Node::DataSome(role, _) = head.node
                            && data_role(role)
                            && let Some(value) = ix.vals[head.succ as usize].single()
                        {
                            data(individual, role, value, e)?;
                        }
                    }
                    if let Some(extra) = &st.extra {
                        for group in &extra.groups {
                            key_poll(bound)?;
                            if let Some(value) = group.val.single() {
                                for &role in &group.roles {
                                    key_poll(bound)?;
                                    if data_role(role) {
                                        data(individual, role, value, e)?;
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(())
            })();
        });
        status?;
    }
    Ok(())
}

/// Minimum key-class membership before building a selective posting index.
/// Below this threshold the direct member-pair loop checks at most 496 pairs with
/// zero extra allocation.
const POSTING_MIN_MEMBERS: usize = 32;

/// Maximum individuals sharing a single value on the chosen posting property before
/// probing another selective property or falling back to the dense member-pair loop.
const DENSE_BUCKET_THRESHOLD: usize = 128;

/// Maximum number of non-universal key properties probed when searching for a
/// non-dense posting index on a multivalued multi-column key.
const MAX_POSTING_PROBES: usize = 8;

/// Cancellation polling stride inside posting density scans.
const POSTING_POLL_STRIDE: usize = 4_096;

#[cfg(test)]
mod key_match_test_hooks {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(super) struct KeyMatchStats {
        pub pair_checks: usize,
        pub posting_used: usize,
        pub dense_fallback: usize,
        pub budget_fallback: usize,
        pub dep_retry_without_posting: usize,
        pub bucket_early_exits: usize,
    }

    thread_local! {
        static STATS: Cell<Option<KeyMatchStats>> = const { Cell::new(None) };
    }

    pub(super) fn with_stats<R>(f: impl FnOnce() -> R) -> (R, KeyMatchStats) {
        let prev = STATS.with(|cell| cell.replace(Some(KeyMatchStats::default())));
        let out = f();
        let captured = STATS.with(|cell| cell.replace(prev)).unwrap_or_default();
        (out, captured)
    }

    pub(super) fn record_pair_check() {
        STATS.with(|cell| {
            if let Some(mut s) = cell.get() {
                s.pair_checks = s.pair_checks.saturating_add(1);
                cell.set(Some(s));
            }
        });
    }

    pub(super) fn record_posting_used() {
        STATS.with(|cell| {
            if let Some(mut s) = cell.get() {
                s.posting_used = s.posting_used.saturating_add(1);
                cell.set(Some(s));
            }
        });
    }

    pub(super) fn record_dense_fallback() {
        STATS.with(|cell| {
            if let Some(mut s) = cell.get() {
                s.dense_fallback = s.dense_fallback.saturating_add(1);
                cell.set(Some(s));
            }
        });
    }

    pub(super) fn record_budget_fallback() {
        STATS.with(|cell| {
            if let Some(mut s) = cell.get() {
                s.budget_fallback = s.budget_fallback.saturating_add(1);
                cell.set(Some(s));
            }
        });
    }

    pub(super) fn record_dep_retry_without_posting() {
        STATS.with(|cell| {
            if let Some(mut s) = cell.get() {
                s.dep_retry_without_posting = s.dep_retry_without_posting.saturating_add(1);
                cell.set(Some(s));
            }
        });
    }

    pub(super) fn record_bucket_early_exit() {
        STATS.with(|cell| {
            if let Some(mut s) = cell.get() {
                s.bucket_early_exits = s.bucket_early_exits.saturating_add(1);
                cell.set(Some(s));
            }
        });
    }
}

#[derive(Clone, Copy)]
enum KeyProp {
    Object(Role),
    Data(Role),
}

/// Exact-capacity optional posting index of row indices (`u32`) into `objects` or `data`.
/// Always admitted non-fatally via [`super::WorldBudget::try_admit_posting`] (never via
/// mandatory admission). `rows` is declared before `_debit` so its buffer is freed before
/// its budget charge is retired.
struct PostingStorage<'b, 'a> {
    rows: Vec<u32>,
    _debit: super::OptionalDebit<'b, 'a>,
}

impl<'b, 'a> PostingStorage<'b, 'a> {
    fn try_new(
        count: usize,
        live: usize,
        budget: Option<&'b super::WorldBudget<'a>>,
        parallel: bool,
    ) -> Result<Option<Self>, Halt> {
        let Some(budget) = budget else {
            return Ok(None);
        };
        let Some(bytes) = count
            .checked_mul(std::mem::size_of::<u32>())
            .filter(|&bytes| bytes <= isize::MAX as usize)
        else {
            return Ok(None);
        };
        if live
            .checked_add(bytes)
            .is_none_or(|total| total > isize::MAX as usize)
        {
            return Ok(None);
        }
        let mut debit = super::OptionalDebit::new(budget, 0);
        match budget.try_admit_posting(bytes, parallel) {
            super::OptionalAdmit::Accepted => {
                debit.add(bytes);
            }
            super::OptionalAdmit::Refused => {
                #[cfg(test)]
                key_match_test_hooks::record_budget_fallback();
                return Ok(None);
            }
            super::OptionalAdmit::Stopped => return Err(Halt::Stopped),
        }
        let mut rows = Vec::new();
        if rows.try_reserve_exact(count).is_err() || rows.capacity() != count {
            drop(rows);
            debit.retire_now();
            #[cfg(test)]
            key_match_test_hooks::record_budget_fallback();
            return Ok(None);
        }
        Ok(Some(Self {
            rows,
            _debit: debit,
        }))
    }

    fn push(&mut self, idx: u32) -> Result<(), Halt> {
        if self.rows.len() == self.rows.capacity() {
            return Err(Halt::Memory(usize::MAX));
        }
        self.rows.push(idx);
        Ok(())
    }
}

/// In-place, zero-allocation heapsort that polls `bound` every `POSTING_POLL_STRIDE`
/// sift steps and supports fallible comparators (for wide-key cancellation polls),
/// returning `Err(Halt::Stopped)` immediately upon cancellation without ever violating
/// a comparator's total-order contract.
fn fallible_heapsort_try_by<T>(
    slice: &mut [T],
    mut cmp: impl FnMut(&T, &T) -> Result<std::cmp::Ordering, Halt>,
    bound: &(dyn Fn(isize) -> bool + Sync),
) -> Result<(), Halt> {
    let len = slice.len();
    if len <= 1 {
        return Ok(());
    }
    let mut steps = 0usize;
    let mut sift_down = |slice: &mut [T], mut root: usize, end: usize| -> Result<(), Halt> {
        loop {
            steps += 1;
            if steps.is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
            let left = 2 * root + 1;
            if left >= end {
                break;
            }
            let mut largest = root;
            if cmp(&slice[left], &slice[largest])? == std::cmp::Ordering::Greater {
                largest = left;
            }
            let right = left + 1;
            if right < end && cmp(&slice[right], &slice[largest])? == std::cmp::Ordering::Greater {
                largest = right;
            }
            if largest == root {
                break;
            }
            slice.swap(root, largest);
            root = largest;
        }
        Ok(())
    };
    for start in (0..len / 2).rev() {
        sift_down(slice, start, len)?;
    }
    for end in (1..len).rev() {
        slice.swap(0, end);
        sift_down(slice, 0, end)?;
    }
    key_poll(bound)
}

/// In-place, zero-allocation heapsort that polls `bound` every `POSTING_POLL_STRIDE`
/// sift steps and returns `Err(Halt::Stopped)` immediately upon cancellation without
/// ever violating a comparator's total-order contract.
fn fallible_heapsort_by<T>(
    slice: &mut [T],
    mut cmp: impl FnMut(&T, &T) -> std::cmp::Ordering,
    bound: &(dyn Fn(isize) -> bool + Sync),
) -> Result<(), Halt> {
    fallible_heapsort_try_by(slice, |a, b| Ok(cmp(a, b)), bound)
}

/// Sorts `slice` in place using `sort_unstable_by` for small slices (`<= POSTING_POLL_STRIDE`)
/// and [`fallible_heapsort_by`] for larger slices so cancellation is polled every
/// `POSTING_POLL_STRIDE` steps without violating comparator totality.
fn sort_posting_by<T>(
    slice: &mut [T],
    cmp: impl FnMut(&T, &T) -> std::cmp::Ordering,
    bound: &(dyn Fn(isize) -> bool + Sync),
) -> Result<(), Halt> {
    key_poll(bound)?;
    if slice.len() <= POSTING_POLL_STRIDE {
        slice.sort_unstable_by(cmp);
        key_poll(bound)
    } else {
        fallible_heapsort_by(slice, cmp, bound)
    }
}

/// Returns whether `a_rows` and `b_rows` (each sorted ascending by value) share any
/// value strictly less than `bucket_val` on property `prop`. Used to emit each
/// multi-valued candidate pair `(a, b)` once, at its minimum shared value on `prop`,
/// without allocating a candidate deduplication set.
fn has_earlier_shared_value<Row, V: Ord + ?Sized>(
    ix: &Index,
    prop: Role,
    bucket_val: &V,
    a_rows: &[Row],
    b_rows: &[Row],
    role_and_value: impl Fn(&Row) -> (Role, &V),
    bound: &(dyn Fn(isize) -> bool + Sync),
) -> Result<bool, Halt> {
    let (mut ai, mut bi) = (0usize, 0usize);
    while ai < a_rows.len() && bi < b_rows.len() {
        key_poll(bound)?;
        let (ra, va) = role_and_value(&a_rows[ai]);
        if va >= bucket_val {
            break;
        }
        if !ix.roles.sub(ra, prop) {
            ai += 1;
            continue;
        }
        let (rb, vb) = role_and_value(&b_rows[bi]);
        if vb >= bucket_val {
            break;
        }
        if !ix.roles.sub(rb, prop) {
            bi += 1;
            continue;
        }
        match va.cmp(vb) {
            std::cmp::Ordering::Less => ai += 1,
            std::cmp::Ordering::Greater => bi += 1,
            std::cmp::Ordering::Equal => return Ok(true),
        }
    }
    Ok(false)
}

/// Mandatory per-key disjoint-set forest over `0..members.len()` backed by [`KeyStorage`].
/// Negative entries store `-component_size` at roots; non-negative entries store the
/// parent index.
struct KeyDsu<'a> {
    parent: KeyStorage<'a, i32>,
    components: usize,
}

impl<'a> KeyDsu<'a> {
    fn new(len: usize, live: usize, reporter: Reporter<'a>) -> Result<Self, Halt> {
        if len > i32::MAX as usize {
            return Err(Halt::Memory(usize::MAX));
        }
        let mut parent = KeyStorage::with_live(len, 0, live, reporter)?;
        parent.rows.resize(len, -1);
        Ok(Self {
            parent,
            components: len,
        })
    }

    fn bytes(&self) -> usize {
        self.parent._scratch.bytes
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent.rows[x] >= 0 {
            let p = self.parent.rows[x] as usize;
            if self.parent.rows[p] >= 0 {
                self.parent.rows[x] = self.parent.rows[p];
            }
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) -> bool {
        let mut ra = self.find(a);
        let mut rb = self.find(b);
        if ra == rb {
            return false;
        }
        if self.parent.rows[ra] > self.parent.rows[rb] {
            std::mem::swap(&mut ra, &mut rb);
        }
        self.parent.rows[ra] += self.parent.rows[rb];
        self.parent.rows[rb] = ra as i32;
        self.components -= 1;
        true
    }

    /// Seeds already-equivalent members from `sources` (sorted by `(context, alias)`).
    /// When `context` is itself a member `a`, every `(a, alias)` in `sources` comes from
    /// `st_a.noms()` and thus already satisfies `st_a.subs.contains(&alias)` in the stable
    /// view.
    fn seed_from_sources(
        &mut self,
        members: &[Ex],
        sources: &[(Ex, Ex)],
        bound: &(dyn Fn(isize) -> bool + Sync),
    ) -> Result<(), Halt> {
        let mut idx = 0usize;
        while idx < sources.len() {
            key_poll(bound)?;
            let ctx = sources[idx].0;
            let mut end = idx + 1;
            while end < sources.len() && sources[end].0 == ctx {
                end += 1;
                if (end - idx).is_multiple_of(POSTING_POLL_STRIDE) {
                    key_poll(bound)?;
                }
            }
            if end - idx >= 2
                && let Ok(owner_idx) = members.binary_search(&ctx)
            {
                for &(_, alias) in &sources[idx..end] {
                    key_poll(bound)?;
                    if alias != ctx
                        && let Ok(alias_idx) = members.binary_search(&alias)
                    {
                        self.union(owner_idx, alias_idx);
                    }
                }
            }
            idx = end;
        }
        Ok(())
    }
}

fn already_merged(view: &dyn View, a: Ex, b: Ex) -> bool {
    let mut merged = false;
    view.with(a, &mut |st, _| merged = st.subs.contains(&b));
    merged
}

fn is_distinct_non_universal(ix: &Index, roles: &[Role], idx: usize) -> bool {
    let p = roles[idx];
    !ix.is_universal(p) && !roles[..idx].contains(&p)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SingleValuedStatus {
    /// Missing at least one non-universal key column; cannot match any other member.
    MissingColumn,
    /// Exactly one distinct value on every non-universal key column.
    SingleValued,
    /// At least one value on every column, and two or more distinct values on at least one.
    MultiValued,
}

fn member_single_valued_status<ObjRow, DataRow>(
    ix: &Index,
    key: &super::index::Key,
    a_objects: &[ObjRow],
    a_data: &[DataRow],
    obj_fields: impl Fn(&ObjRow) -> (Ex, Role, &Ex) + Copy,
    data_fields: impl Fn(&DataRow) -> (Ex, Role, &Value) + Copy,
    bound: &(dyn Fn(isize) -> bool + Sync),
) -> Result<SingleValuedStatus, Halt> {
    let mut any_multi = false;
    for idx in 0..key.objects.len() {
        key_poll(bound)?;
        if !is_distinct_non_universal(ix, &key.objects, idx) {
            continue;
        }
        let p = key.objects[idx];
        let mut first: Option<&Ex> = None;
        for row in a_objects {
            key_poll(bound)?;
            let (_, r, v) = obj_fields(row);
            if !ix.roles.sub(r, p) {
                continue;
            }
            match first {
                None => first = Some(v),
                Some(fv) if fv != v => {
                    any_multi = true;
                    break;
                }
                Some(_) => {}
            }
        }
        if first.is_none() {
            return Ok(SingleValuedStatus::MissingColumn);
        }
    }
    for idx in 0..key.data.len() {
        key_poll(bound)?;
        if !is_distinct_non_universal(ix, &key.data, idx) {
            continue;
        }
        let p = key.data[idx];
        let mut first: Option<&Value> = None;
        for row in a_data {
            key_poll(bound)?;
            let (_, r, v) = data_fields(row);
            if !ix.roles.sub(r, p) {
                continue;
            }
            match first {
                None => first = Some(v),
                Some(fv) if fv != v => {
                    any_multi = true;
                    break;
                }
                Some(_) => {}
            }
        }
        if first.is_none() {
            return Ok(SingleValuedStatus::MissingColumn);
        }
    }
    Ok(if any_multi {
        SingleValuedStatus::MultiValued
    } else {
        SingleValuedStatus::SingleValued
    })
}

/// Spans every identical-value bucket of a 1-column key directly (`b - 1` edges per
/// bucket) using an optional sorted [`PostingStorage`] and the per-key [`KeyDsu`].
///
/// Returns `Ok(None)` if the optional posting could not be admitted (caller falls back to
/// dense matching), `Ok(Some(true))` on completion, or `Ok(Some(false))` when the caller
/// requested [`EmitControl::RetryWithoutPosting`].
#[allow(clippy::too_many_arguments)]
fn span_one_column_posting<'b, 'a, Row, V: Ord + ?Sized>(
    ix: &Index,
    view: &dyn View,
    prop: Role,
    members: &[Ex],
    rows: &[Row],
    fields: impl Fn(&Row) -> (Ex, Role, &V) + Copy,
    dsu: &mut KeyDsu<'_>,
    held: usize,
    budget: Option<&'b super::WorldBudget<'a>>,
    parallel: bool,
    bound: &(dyn Fn(isize) -> bool + Sync),
    mut emit_edge: impl FnMut(Ex, Ex, usize, usize) -> Result<EmitControl, Halt>,
) -> Result<Option<bool>, Halt> {
    if rows.len() > u32::MAX as usize {
        return Ok(None);
    }
    let mut prop_count = 0usize;
    for row in rows {
        key_poll(bound)?;
        if ix.roles.sub(fields(row).1, prop) {
            prop_count = prop_count.saturating_add(1);
        }
    }
    let Some(mut posting) = PostingStorage::try_new(prop_count, held, budget, parallel)? else {
        return Ok(None);
    };
    for (idx, row) in rows.iter().enumerate() {
        key_poll(bound)?;
        if ix.roles.sub(fields(row).1, prop) {
            posting.push(idx as u32)?;
        }
    }
    sort_posting_by(
        &mut posting.rows,
        |&a, &b| {
            let (oa, _, va) = fields(&rows[a as usize]);
            let (ob, _, vb) = fields(&rows[b as usize]);
            va.cmp(vb).then_with(|| oa.cmp(&ob))
        },
        bound,
    )?;
    if !posting.rows.is_empty() {
        let mut write = 1usize;
        for read in 1..posting.rows.len() {
            if read.is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
            let (op, _, vp) = fields(&rows[posting.rows[write - 1] as usize]);
            let (oc, _, vc) = fields(&rows[posting.rows[read] as usize]);
            if vp != vc || op != oc {
                posting.rows[write] = posting.rows[read];
                write += 1;
            }
        }
        posting.rows.truncate(write);
    }
    #[cfg(test)]
    key_match_test_hooks::record_posting_used();
    let mut run_start = 0usize;
    while run_start < posting.rows.len() && dsu.components > 1 {
        key_poll(bound)?;
        let bucket_val = fields(&rows[posting.rows[run_start] as usize]).2;
        let mut run_end = run_start + 1;
        while run_end < posting.rows.len()
            && fields(&rows[posting.rows[run_end] as usize]).2 == bucket_val
        {
            run_end += 1;
            if (run_end - run_start).is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
        }
        if run_end - run_start >= 2 {
            let anchor_row = posting.rows[run_start] as usize;
            let anchor = fields(&rows[anchor_row]).0;
            let anchor_idx = members
                .binary_search(&anchor)
                .map_err(|_| Halt::Memory(usize::MAX))?;
            for &b_row_u32 in &posting.rows[(run_start + 1)..run_end] {
                key_poll(bound)?;
                let b_row = b_row_u32 as usize;
                let b = fields(&rows[b_row]).0;
                let b_idx = members
                    .binary_search(&b)
                    .map_err(|_| Halt::Memory(usize::MAX))?;
                if dsu.find(anchor_idx) == dsu.find(b_idx) {
                    continue;
                }
                if already_merged(view, anchor, b) {
                    dsu.union(anchor_idx, b_idx);
                    if dsu.components <= 1 {
                        break;
                    }
                    continue;
                }
                debug_assert!(anchor < b);
                #[cfg(test)]
                key_match_test_hooks::record_pair_check();
                match emit_edge(anchor, b, anchor_row, b_row)? {
                    EmitControl::RetryWithoutPosting => {
                        drop(posting);
                        return Ok(Some(false));
                    }
                    EmitControl::Matched => {
                        dsu.union(anchor_idx, b_idx);
                        if dsu.components <= 1 {
                            break;
                        }
                    }
                    EmitControl::NoMatch => {}
                }
            }
        }
        run_start = run_end;
    }
    Ok(Some(true))
}

/// Groups a single-valued multi-column key by its complete value tuple using optional
/// [`PostingStorage`] buffers and spans each identical-tuple bucket directly (`b - 1`
/// edges, 0 pair checks on unique tuples).
#[allow(clippy::too_many_arguments)]
fn span_single_valued_tuples<'b, 'a, ObjRow, DataRow>(
    ix: &Index,
    view: &dyn View,
    key: &super::index::Key,
    non_univ_obj: usize,
    non_univ_data: usize,
    participating_count: usize,
    members: &[Ex],
    objects: &[ObjRow],
    data: &[DataRow],
    obj_fields: impl Fn(&ObjRow) -> (Ex, Role, &Ex) + Copy,
    data_fields: impl Fn(&DataRow) -> (Ex, Role, &Value) + Copy,
    dsu: &mut KeyDsu<'_>,
    held: usize,
    budget: Option<&'b super::WorldBudget<'a>>,
    parallel: bool,
    bound: &(dyn Fn(isize) -> bool + Sync),
    mut visit: impl FnMut(
        Ex,
        Ex,
        &[ObjRow],
        &[DataRow],
        &[ObjRow],
        &[DataRow],
        bool,
    ) -> Result<EmitControl, Halt>,
) -> Result<Option<bool>, Halt> {
    if members.len() > u32::MAX as usize
        || objects.len() > u32::MAX as usize
        || data.len() > u32::MAX as usize
    {
        return Ok(None);
    }
    let Some(stride) = non_univ_obj
        .checked_add(non_univ_data)
        .and_then(|cols| cols.checked_add(1))
    else {
        return Ok(None);
    };
    let Some(tuple_len) = participating_count.checked_mul(stride) else {
        return Ok(None);
    };
    let Some(mut order) = PostingStorage::try_new(participating_count, held, budget, parallel)?
    else {
        return Ok(None);
    };
    let order_bytes = participating_count
        .checked_mul(std::mem::size_of::<u32>())
        .and_then(|b| held.checked_add(b))
        .unwrap_or(usize::MAX);
    let Some(mut tuples) = PostingStorage::try_new(tuple_len, order_bytes, budget, parallel)?
    else {
        drop(order);
        return Ok(None);
    };
    let (mut obj_cursor, mut data_cursor) = (0usize, 0usize);
    let mut slot = 0u32;
    for (mi, &a) in members.iter().enumerate() {
        key_poll(bound)?;
        let mut obj_steps = 0usize;
        while obj_cursor < objects.len() && obj_fields(&objects[obj_cursor]).0 < a {
            obj_cursor += 1;
            obj_steps += 1;
            if obj_steps.is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
        }
        let obj_start = obj_cursor;
        while obj_cursor < objects.len() && obj_fields(&objects[obj_cursor]).0 == a {
            obj_cursor += 1;
            obj_steps += 1;
            if obj_steps.is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
        }
        let mut data_steps = 0usize;
        while data_cursor < data.len() && data_fields(&data[data_cursor]).0 < a {
            data_cursor += 1;
            data_steps += 1;
            if data_steps.is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
        }
        let data_start = data_cursor;
        while data_cursor < data.len() && data_fields(&data[data_cursor]).0 == a {
            data_cursor += 1;
            data_steps += 1;
            if data_steps.is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
        }
        let a_objects = &objects[obj_start..obj_cursor];
        let a_data = &data[data_start..data_cursor];
        if member_single_valued_status(ix, key, a_objects, a_data, obj_fields, data_fields, bound)?
            != SingleValuedStatus::SingleValued
        {
            continue;
        }
        order.push(slot)?;
        slot += 1;
        tuples.push(mi as u32)?;
        for idx in 0..key.objects.len() {
            key_poll(bound)?;
            if !is_distinct_non_universal(ix, &key.objects, idx) {
                continue;
            }
            let p = key.objects[idx];
            let local = a_objects
                .iter()
                .position(|row| ix.roles.sub(obj_fields(row).1, p))
                .ok_or(Halt::Memory(usize::MAX))?;
            tuples.push((obj_start + local) as u32)?;
        }
        for idx in 0..key.data.len() {
            key_poll(bound)?;
            if !is_distinct_non_universal(ix, &key.data, idx) {
                continue;
            }
            let p = key.data[idx];
            let local = a_data
                .iter()
                .position(|row| ix.roles.sub(data_fields(row).1, p))
                .ok_or(Halt::Memory(usize::MAX))?;
            tuples.push((data_start + local) as u32)?;
        }
    }
    let tuple_rows = &tuples.rows;
    fallible_heapsort_try_by(
        &mut order.rows,
        |&sa, &sb| {
            let ba = (sa as usize) * stride;
            let bb = (sb as usize) * stride;
            for c in 0..non_univ_obj {
                if c.is_multiple_of(POSTING_POLL_STRIDE) {
                    key_poll(bound)?;
                }
                let va = obj_fields(&objects[tuple_rows[ba + 1 + c] as usize]).2;
                let vb = obj_fields(&objects[tuple_rows[bb + 1 + c] as usize]).2;
                let ord = va.cmp(vb);
                if ord != std::cmp::Ordering::Equal {
                    return Ok(ord);
                }
            }
            for c in 0..non_univ_data {
                if c.is_multiple_of(POSTING_POLL_STRIDE) {
                    key_poll(bound)?;
                }
                let va = data_fields(&data[tuple_rows[ba + 1 + non_univ_obj + c] as usize]).2;
                let vb = data_fields(&data[tuple_rows[bb + 1 + non_univ_obj + c] as usize]).2;
                let ord = va.cmp(vb);
                if ord != std::cmp::Ordering::Equal {
                    return Ok(ord);
                }
            }
            Ok(tuple_rows[ba].cmp(&tuple_rows[bb]))
        },
        bound,
    )?;
    let same_tuple = |sa: u32, sb: u32| -> Result<bool, Halt> {
        let ba = (sa as usize) * stride;
        let bb = (sb as usize) * stride;
        for c in 0..non_univ_obj {
            if c.is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
            let va = obj_fields(&objects[tuple_rows[ba + 1 + c] as usize]).2;
            let vb = obj_fields(&objects[tuple_rows[bb + 1 + c] as usize]).2;
            if va != vb {
                return Ok(false);
            }
        }
        for c in 0..non_univ_data {
            if c.is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
            let va = data_fields(&data[tuple_rows[ba + 1 + non_univ_obj + c] as usize]).2;
            let vb = data_fields(&data[tuple_rows[bb + 1 + non_univ_obj + c] as usize]).2;
            if va != vb {
                return Ok(false);
            }
        }
        Ok(true)
    };
    #[cfg(test)]
    key_match_test_hooks::record_posting_used();
    let mut run_start = 0usize;
    while run_start < order.rows.len() && dsu.components > 1 {
        key_poll(bound)?;
        let anchor_slot = order.rows[run_start];
        let mut run_end = run_start + 1;
        while run_end < order.rows.len() && same_tuple(anchor_slot, order.rows[run_end])? {
            run_end += 1;
            if (run_end - run_start).is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
        }
        if run_end - run_start >= 2 {
            let anchor_idx = tuple_rows[(anchor_slot as usize) * stride] as usize;
            let anchor = members[anchor_idx];
            let mut anchor_slices: Option<(&[ObjRow], &[DataRow])> = None;
            for &b_slot in &order.rows[(run_start + 1)..run_end] {
                key_poll(bound)?;
                let b_idx = tuple_rows[(b_slot as usize) * stride] as usize;
                if dsu.find(anchor_idx) == dsu.find(b_idx) {
                    continue;
                }
                let b = members[b_idx];
                if already_merged(view, anchor, b) {
                    dsu.union(anchor_idx, b_idx);
                    if dsu.components <= 1 {
                        break;
                    }
                    continue;
                }
                debug_assert!(anchor < b);
                let (a_objects, a_data) = *anchor_slices.get_or_insert_with(|| {
                    (
                        owned(objects, anchor, |r| obj_fields(r).0),
                        owned(data, anchor, |r| data_fields(r).0),
                    )
                });
                let b_objects = owned(objects, b, |r| obj_fields(r).0);
                let b_data = owned(data, b, |r| data_fields(r).0);
                #[cfg(test)]
                key_match_test_hooks::record_pair_check();
                match visit(anchor, b, a_objects, a_data, b_objects, b_data, true)? {
                    EmitControl::RetryWithoutPosting => {
                        drop(tuples);
                        drop(order);
                        return Ok(Some(false));
                    }
                    EmitControl::Matched => {
                        dsu.union(anchor_idx, b_idx);
                        if dsu.components <= 1 {
                            break;
                        }
                    }
                    EmitControl::NoMatch => {}
                }
            }
        }
        run_start = run_end;
    }
    Ok(Some(true))
}

/// Streams candidates from an accepted selective posting for a multivalued multi-column
/// key, skipping pairs already connected in `dsu` before verification and stopping each
/// bucket once all of its owners share one provisional DSU component.
#[allow(clippy::too_many_arguments)]
fn scan_multivalued_posting_column<'b, 'a, Row, V: Ord + ?Sized, ObjRow, DataRow>(
    ix: &Index,
    view: &dyn View,
    prop: Role,
    posting: PostingStorage<'b, 'a>,
    members: &[Ex],
    prop_rows: &[Row],
    prop_fields: impl Fn(&Row) -> (Ex, Role, &V) + Copy,
    objects: &[ObjRow],
    data: &[DataRow],
    obj_fields: impl Fn(&ObjRow) -> (Ex, Role, &Ex) + Copy,
    data_fields: impl Fn(&DataRow) -> (Ex, Role, &Value) + Copy,
    owner_prop_rows: impl for<'s> Fn(&'s [ObjRow], &'s [DataRow]) -> &'s [Row] + Copy,
    dsu: &mut KeyDsu<'_>,
    held_with_posting: usize,
    budget: Option<&'b super::WorldBudget<'a>>,
    parallel: bool,
    bound: &(dyn Fn(isize) -> bool + Sync),
    mut visit: impl FnMut(
        Ex,
        Ex,
        &[ObjRow],
        &[DataRow],
        &[ObjRow],
        &[DataRow],
        bool,
    ) -> Result<EmitControl, Halt>,
) -> Result<bool, Halt> {
    let mut seen_epoch =
        PostingStorage::try_new(members.len(), held_with_posting, budget, parallel)?;
    if let Some(ref mut se) = seen_epoch {
        se.rows.resize(members.len(), 0);
    }
    let mut epoch = 0u32;
    #[cfg(test)]
    key_match_test_hooks::record_posting_used();
    let mut run_start = 0usize;
    while run_start < posting.rows.len() && dsu.components > 1 {
        key_poll(bound)?;
        let bucket_val = prop_fields(&prop_rows[posting.rows[run_start] as usize]).2;
        let mut run_end = run_start + 1;
        while run_end < posting.rows.len()
            && prop_fields(&prop_rows[posting.rows[run_end] as usize]).2 == bucket_val
        {
            run_end += 1;
            if (run_end - run_start).is_multiple_of(POSTING_POLL_STRIDE) {
                key_poll(bound)?;
            }
        }
        if run_end - run_start >= 2 {
            let mut bucket_comps = if let Some(ref mut se) = seen_epoch {
                if epoch == u32::MAX {
                    se.rows.fill(0);
                    epoch = 1;
                } else {
                    epoch += 1;
                }
                let mut comps = 0usize;
                for &row_u32 in &posting.rows[run_start..run_end] {
                    key_poll(bound)?;
                    let owner = prop_fields(&prop_rows[row_u32 as usize]).0;
                    let idx = members
                        .binary_search(&owner)
                        .map_err(|_| Halt::Memory(usize::MAX))?;
                    let root = dsu.find(idx);
                    if se.rows[root] != epoch {
                        se.rows[root] = epoch;
                        comps += 1;
                    }
                }
                comps
            } else {
                usize::MAX
            };
            if bucket_comps <= 1 {
                #[cfg(test)]
                key_match_test_hooks::record_bucket_early_exit();
                run_start = run_end;
                continue;
            }
            for i in run_start..run_end {
                if bucket_comps <= 1 || dsu.components <= 1 {
                    #[cfg(test)]
                    key_match_test_hooks::record_bucket_early_exit();
                    break;
                }
                let a = prop_fields(&prop_rows[posting.rows[i] as usize]).0;
                let a_idx = members
                    .binary_search(&a)
                    .map_err(|_| Halt::Memory(usize::MAX))?;
                let mut a_slices: Option<(&[ObjRow], &[DataRow])> = None;
                for j in (i + 1)..run_end {
                    key_poll(bound)?;
                    let b = prop_fields(&prop_rows[posting.rows[j] as usize]).0;
                    let b_idx = members
                        .binary_search(&b)
                        .map_err(|_| Halt::Memory(usize::MAX))?;
                    if dsu.find(a_idx) == dsu.find(b_idx) {
                        continue;
                    }
                    if already_merged(view, a, b) {
                        if dsu.union(a_idx, b_idx) {
                            bucket_comps = bucket_comps.saturating_sub(1);
                        }
                        if bucket_comps <= 1 || dsu.components <= 1 {
                            break;
                        }
                        continue;
                    }
                    let (a_objects, a_data) = *a_slices.get_or_insert_with(|| {
                        (
                            owned(objects, a, |r| obj_fields(r).0),
                            owned(data, a, |r| data_fields(r).0),
                        )
                    });
                    let b_objects = owned(objects, b, |r| obj_fields(r).0);
                    let b_data = owned(data, b, |r| data_fields(r).0);
                    if has_earlier_shared_value(
                        ix,
                        prop,
                        bucket_val,
                        owner_prop_rows(a_objects, a_data),
                        owner_prop_rows(b_objects, b_data),
                        |r| {
                            let (_, role, val) = prop_fields(r);
                            (role, val)
                        },
                        bound,
                    )? {
                        continue;
                    }
                    debug_assert!(a < b);
                    #[cfg(test)]
                    key_match_test_hooks::record_pair_check();
                    match visit(a, b, a_objects, a_data, b_objects, b_data, true)? {
                        EmitControl::RetryWithoutPosting => {
                            drop(seen_epoch);
                            drop(posting);
                            return Ok(false);
                        }
                        EmitControl::Matched => {
                            if dsu.union(a_idx, b_idx) {
                                bucket_comps = bucket_comps.saturating_sub(1);
                            }
                            if bucket_comps <= 1 || dsu.components <= 1 {
                                break;
                            }
                        }
                        EmitControl::NoMatch => {}
                    }
                }
            }
        }
        run_start = run_end;
    }
    Ok(true)
}

/// Generates a spanning forest of member edges `(a, b)` (with `a < b`, not yet merged)
/// that satisfy `key`, feeding each edge into `visit` for full `HasKey` verification and
/// witness extraction.
///
/// Selects the linear spanning strategy for the key's shape:
/// - **All-universal key:** spans the member set directly (`m - 1` edges).
/// - **1-column key:** spans each identical-value posting bucket directly (`b - 1` edges).
/// - **Single-valued multi-column key:** groups by complete value tuple and spans each
///   identical-tuple bucket directly (`b - 1` edges, 0 pair checks on unique tuples).
/// - **Multivalued multi-column key:** streams candidates from a selective posting, skips
///   already-connected endpoints via the temporary DSU before verification, and stops each
///   bucket once all of its owners share one provisional DSU component.
/// - **Fallback (small membership, callback path, tight/parallel budget, or all-dense
///   multivalued):** scans member pairs with the same temporary DSU so at most `m - 1`
///   spanning edges are emitted.
///
/// Returns `Ok(true)` when the key completed, or `Ok(false)` when `visit` returned
/// [`EmitControl::RetryWithoutPosting`] (after dropping any live optional posting).
#[allow(clippy::too_many_arguments)]
fn for_each_key_forest_edge<'r, 'b, 'a, ObjRow, DataRow>(
    ix: &Index,
    view: &dyn View,
    key: &super::index::Key,
    members: &[Ex],
    sources: &[(Ex, Ex)],
    objects: &[ObjRow],
    data: &[DataRow],
    obj_fields: impl Fn(&ObjRow) -> (Ex, Role, &Ex) + Copy,
    data_fields: impl Fn(&DataRow) -> (Ex, Role, &Value) + Copy,
    held: usize,
    reporter: Reporter<'r>,
    budget: Option<&'b super::WorldBudget<'a>>,
    parallel: bool,
    bound: &(dyn Fn(isize) -> bool + Sync),
    mut visit: impl FnMut(
        Ex,
        Ex,
        &[ObjRow],
        &[DataRow],
        &[ObjRow],
        &[DataRow],
        bool,
    ) -> Result<EmitControl, Halt>,
) -> Result<bool, Halt> {
    let mut non_univ_obj = 0usize;
    let mut single_prop: Option<KeyProp> = None;
    for idx in 0..key.objects.len() {
        key_poll(bound)?;
        if !is_distinct_non_universal(ix, &key.objects, idx) {
            continue;
        }
        let p = key.objects[idx];
        non_univ_obj += 1;
        single_prop = Some(KeyProp::Object(p));
        let mut count = 0usize;
        for row in objects {
            key_poll(bound)?;
            if ix.roles.sub(obj_fields(row).1, p) {
                count = count.saturating_add(1);
                if count >= 2 {
                    break;
                }
            }
        }
        if count < 2 {
            return Ok(true);
        }
    }
    let mut non_univ_data = 0usize;
    for idx in 0..key.data.len() {
        key_poll(bound)?;
        if !is_distinct_non_universal(ix, &key.data, idx) {
            continue;
        }
        let p = key.data[idx];
        non_univ_data += 1;
        single_prop = Some(KeyProp::Data(p));
        let mut count = 0usize;
        for row in data {
            key_poll(bound)?;
            if ix.roles.sub(data_fields(row).1, p) {
                count = count.saturating_add(1);
                if count >= 2 {
                    break;
                }
            }
        }
        if count < 2 {
            return Ok(true);
        }
    }
    let non_univ_total = non_univ_obj + non_univ_data;

    // Two-member fast path: at most one candidate pair exists, so skip DSU allocation to
    // keep minimal mandatory owner counts intact.
    if members.len() == 2 {
        #[cfg(test)]
        key_match_test_hooks::record_dense_fallback();
        let (a, b) = (members[0], members[1]);
        key_poll(bound)?;
        if !already_merged(view, a, b) {
            let (a_objects, a_data) = (
                owned(objects, a, |r| obj_fields(r).0),
                owned(data, a, |r| data_fields(r).0),
            );
            let (b_objects, b_data) = (
                owned(objects, b, |r| obj_fields(r).0),
                owned(data, b, |r| data_fields(r).0),
            );
            #[cfg(test)]
            key_match_test_hooks::record_pair_check();
            let _ = visit(a, b, a_objects, a_data, b_objects, b_data, false)?;
        }
        return Ok(true);
    }

    let mut dsu = KeyDsu::new(members.len(), held, reporter)?;
    dsu.seed_from_sources(members, sources, bound)?;
    if dsu.components <= 1 {
        return Ok(true);
    }
    let held_with_dsu = key_live(&[held, dsu.bytes()])?;

    // Case 1: All-universal key — span the member set directly (`m - 1` edges).
    if non_univ_total == 0 {
        let anchor = members[0];
        for (j, &b) in members.iter().enumerate().skip(1) {
            key_poll(bound)?;
            if dsu.find(0) == dsu.find(j) {
                continue;
            }
            if already_merged(view, anchor, b) {
                dsu.union(0, j);
                if dsu.components <= 1 {
                    break;
                }
                continue;
            }
            #[cfg(test)]
            key_match_test_hooks::record_pair_check();
            match visit(anchor, b, &[], &[], &[], &[], false)? {
                EmitControl::Matched => {
                    dsu.union(0, j);
                    if dsu.components <= 1 {
                        break;
                    }
                }
                EmitControl::NoMatch => {}
                EmitControl::RetryWithoutPosting => unreachable!(),
            }
        }
        return Ok(true);
    }

    // Case 2: 1-column key — span each identical-value posting bucket directly (`b - 1`).
    if non_univ_total == 1
        && budget.is_some()
        && members.len() >= POSTING_MIN_MEMBERS
        && let Some(prop) = single_prop
    {
        let res = match prop {
            KeyProp::Object(p) => span_one_column_posting(
                ix,
                view,
                p,
                members,
                objects,
                obj_fields,
                &mut dsu,
                held_with_dsu,
                budget,
                parallel,
                bound,
                |a, b, a_row, b_row| {
                    visit(
                        a,
                        b,
                        &objects[a_row..a_row + 1],
                        &[],
                        &objects[b_row..b_row + 1],
                        &[],
                        true,
                    )
                },
            )?,
            KeyProp::Data(p) => span_one_column_posting(
                ix,
                view,
                p,
                members,
                data,
                data_fields,
                &mut dsu,
                held_with_dsu,
                budget,
                parallel,
                bound,
                |a, b, a_row, b_row| {
                    visit(
                        a,
                        b,
                        &[],
                        &data[a_row..a_row + 1],
                        &[],
                        &data[b_row..b_row + 1],
                        true,
                    )
                },
            )?,
        };
        if let Some(done) = res {
            return Ok(done);
        }
    }

    // Case 3 & Case 4: Multi-column keys (`non_univ_total >= 2`).
    if non_univ_total >= 2 {
        let mut single_valued = true;
        let mut participating_count = 0usize;
        let (mut obj_cursor, mut data_cursor) = (0usize, 0usize);
        for &a in members {
            key_poll(bound)?;
            while obj_cursor < objects.len() && obj_fields(&objects[obj_cursor]).0 < a {
                obj_cursor += 1;
            }
            let obj_start = obj_cursor;
            while obj_cursor < objects.len() && obj_fields(&objects[obj_cursor]).0 == a {
                obj_cursor += 1;
            }
            while data_cursor < data.len() && data_fields(&data[data_cursor]).0 < a {
                data_cursor += 1;
            }
            let data_start = data_cursor;
            while data_cursor < data.len() && data_fields(&data[data_cursor]).0 == a {
                data_cursor += 1;
            }
            match member_single_valued_status(
                ix,
                key,
                &objects[obj_start..obj_cursor],
                &data[data_start..data_cursor],
                obj_fields,
                data_fields,
                bound,
            )? {
                SingleValuedStatus::MissingColumn => {}
                SingleValuedStatus::SingleValued => {
                    participating_count += 1;
                }
                SingleValuedStatus::MultiValued => {
                    single_valued = false;
                    break;
                }
            }
        }
        if single_valued && participating_count < 2 {
            return Ok(true);
        }
        if single_valued
            && budget.is_some()
            && members.len() >= POSTING_MIN_MEMBERS
            && let Some(done) = span_single_valued_tuples(
                ix,
                view,
                key,
                non_univ_obj,
                non_univ_data,
                participating_count,
                members,
                objects,
                data,
                obj_fields,
                data_fields,
                &mut dsu,
                held_with_dsu,
                budget,
                parallel,
                bound,
                &mut visit,
            )?
        {
            return Ok(done);
        }

        // Case 4: Multivalued multi-column (or single-valued tuple buffer refused under
        // tight budget) — probe up to `MAX_POSTING_PROBES` properties for a non-dense
        // selective posting, streaming candidates through DSU + bucket-component stop.
        if budget.is_some() && members.len() >= POSTING_MIN_MEMBERS {
            let dense_pairs = members
                .len()
                .saturating_mul(members.len().saturating_sub(1))
                / 2;
            let max_total_bucket_pairs = dense_pairs / 2;
            let mut tried_mask = 0u64;
            for probe in 0..MAX_POSTING_PROBES {
                key_poll(bound)?;
                let mut best: Option<(usize, KeyProp, usize)> = None;
                let mut last_untried: Option<(usize, KeyProp, usize)> = None;
                let mut slot = 0usize;
                for idx in 0..key.objects.len() {
                    if slot >= 64 {
                        break;
                    }
                    if !is_distinct_non_universal(ix, &key.objects, idx) {
                        continue;
                    }
                    let bit = 1u64 << slot;
                    slot += 1;
                    if (tried_mask & bit) != 0 {
                        continue;
                    }
                    let p = key.objects[idx];
                    let mut count = 0usize;
                    for row in objects {
                        key_poll(bound)?;
                        if ix.roles.sub(obj_fields(row).1, p) {
                            count = count.saturating_add(1);
                        }
                    }
                    let cand = (slot - 1, KeyProp::Object(p), count);
                    if best.is_none_or(|(_, _, best_count)| count < best_count) {
                        best = Some(cand);
                    }
                    last_untried = Some(cand);
                }
                for idx in 0..key.data.len() {
                    if slot >= 64 {
                        break;
                    }
                    if !is_distinct_non_universal(ix, &key.data, idx) {
                        continue;
                    }
                    let bit = 1u64 << slot;
                    slot += 1;
                    if (tried_mask & bit) != 0 {
                        continue;
                    }
                    let p = key.data[idx];
                    let mut count = 0usize;
                    for row in data {
                        key_poll(bound)?;
                        if ix.roles.sub(data_fields(row).1, p) {
                            count = count.saturating_add(1);
                        }
                    }
                    let cand = (slot - 1, KeyProp::Data(p), count);
                    if best.is_none_or(|(_, _, best_count)| count < best_count) {
                        best = Some(cand);
                    }
                    last_untried = Some(cand);
                }
                // On the final probe of a very wide key, prefer the final untried column
                // so a unique tail column after many dense prefix columns is still probed.
                let chosen =
                    if probe + 1 == MAX_POSTING_PROBES && non_univ_total > MAX_POSTING_PROBES {
                        last_untried.or(best)
                    } else {
                        best
                    };
                let Some((best_slot, prop, prop_count)) = chosen else {
                    break;
                };
                tried_mask |= 1u64 << best_slot;
                let max_rows = match prop {
                    KeyProp::Object(_) => objects.len(),
                    KeyProp::Data(_) => data.len(),
                };
                if max_rows > u32::MAX as usize {
                    break;
                }
                let Some(mut posting) =
                    PostingStorage::try_new(prop_count, held_with_dsu, budget, parallel)?
                else {
                    break;
                };
                let posting_bytes = prop_count
                    .checked_mul(std::mem::size_of::<u32>())
                    .and_then(|b| held_with_dsu.checked_add(b))
                    .unwrap_or(usize::MAX);
                match prop {
                    KeyProp::Object(p) => {
                        for (idx, row) in objects.iter().enumerate() {
                            key_poll(bound)?;
                            if ix.roles.sub(obj_fields(row).1, p) {
                                posting.push(idx as u32)?;
                            }
                        }
                        sort_posting_by(
                            &mut posting.rows,
                            |&a, &b| {
                                let (oa, _, va) = obj_fields(&objects[a as usize]);
                                let (ob, _, vb) = obj_fields(&objects[b as usize]);
                                va.cmp(vb).then_with(|| oa.cmp(&ob))
                            },
                            bound,
                        )?;
                        if !posting.rows.is_empty() {
                            let mut write = 1usize;
                            for read in 1..posting.rows.len() {
                                if read.is_multiple_of(POSTING_POLL_STRIDE) {
                                    key_poll(bound)?;
                                }
                                let (op, _, vp) =
                                    obj_fields(&objects[posting.rows[write - 1] as usize]);
                                let (oc, _, vc) = obj_fields(&objects[posting.rows[read] as usize]);
                                if vp != vc || op != oc {
                                    posting.rows[write] = posting.rows[read];
                                    write += 1;
                                }
                            }
                            posting.rows.truncate(write);
                        }
                        let mut dense = false;
                        let mut total_bucket_pairs = 0usize;
                        let mut scanned = 0usize;
                        let mut run_start = 0usize;
                        while run_start < posting.rows.len() {
                            key_poll(bound)?;
                            let v = obj_fields(&objects[posting.rows[run_start] as usize]).2;
                            let mut run_end = run_start + 1;
                            while run_end < posting.rows.len()
                                && obj_fields(&objects[posting.rows[run_end] as usize]).2 == v
                            {
                                run_end += 1;
                                scanned += 1;
                                if scanned.is_multiple_of(POSTING_POLL_STRIDE) {
                                    key_poll(bound)?;
                                }
                                if run_end - run_start > DENSE_BUCKET_THRESHOLD {
                                    dense = true;
                                    break;
                                }
                            }
                            if dense {
                                break;
                            }
                            let run_len = run_end - run_start;
                            let bucket_pairs =
                                run_len.saturating_mul(run_len.saturating_sub(1)) / 2;
                            total_bucket_pairs = total_bucket_pairs.saturating_add(bucket_pairs);
                            if total_bucket_pairs >= max_total_bucket_pairs {
                                dense = true;
                                break;
                            }
                            run_start = run_end;
                        }
                        if dense {
                            drop(posting);
                            continue;
                        }
                        return scan_multivalued_posting_column(
                            ix,
                            view,
                            p,
                            posting,
                            members,
                            objects,
                            obj_fields,
                            objects,
                            data,
                            obj_fields,
                            data_fields,
                            |o, _| o,
                            &mut dsu,
                            posting_bytes,
                            budget,
                            parallel,
                            bound,
                            visit,
                        );
                    }
                    KeyProp::Data(p) => {
                        for (idx, row) in data.iter().enumerate() {
                            key_poll(bound)?;
                            if ix.roles.sub(data_fields(row).1, p) {
                                posting.push(idx as u32)?;
                            }
                        }
                        sort_posting_by(
                            &mut posting.rows,
                            |&a, &b| {
                                let (oa, _, va) = data_fields(&data[a as usize]);
                                let (ob, _, vb) = data_fields(&data[b as usize]);
                                va.cmp(vb).then_with(|| oa.cmp(&ob))
                            },
                            bound,
                        )?;
                        if !posting.rows.is_empty() {
                            let mut write = 1usize;
                            for read in 1..posting.rows.len() {
                                if read.is_multiple_of(POSTING_POLL_STRIDE) {
                                    key_poll(bound)?;
                                }
                                let (op, _, vp) =
                                    data_fields(&data[posting.rows[write - 1] as usize]);
                                let (oc, _, vc) = data_fields(&data[posting.rows[read] as usize]);
                                if vp != vc || op != oc {
                                    posting.rows[write] = posting.rows[read];
                                    write += 1;
                                }
                            }
                            posting.rows.truncate(write);
                        }
                        let mut dense = false;
                        let mut total_bucket_pairs = 0usize;
                        let mut scanned = 0usize;
                        let mut run_start = 0usize;
                        while run_start < posting.rows.len() {
                            key_poll(bound)?;
                            let v = data_fields(&data[posting.rows[run_start] as usize]).2;
                            let mut run_end = run_start + 1;
                            while run_end < posting.rows.len()
                                && data_fields(&data[posting.rows[run_end] as usize]).2 == v
                            {
                                run_end += 1;
                                scanned += 1;
                                if scanned.is_multiple_of(POSTING_POLL_STRIDE) {
                                    key_poll(bound)?;
                                }
                                if run_end - run_start > DENSE_BUCKET_THRESHOLD {
                                    dense = true;
                                    break;
                                }
                            }
                            if dense {
                                break;
                            }
                            let run_len = run_end - run_start;
                            let bucket_pairs =
                                run_len.saturating_mul(run_len.saturating_sub(1)) / 2;
                            total_bucket_pairs = total_bucket_pairs.saturating_add(bucket_pairs);
                            if total_bucket_pairs >= max_total_bucket_pairs {
                                dense = true;
                                break;
                            }
                            run_start = run_end;
                        }
                        if dense {
                            drop(posting);
                            continue;
                        }
                        return scan_multivalued_posting_column(
                            ix,
                            view,
                            p,
                            posting,
                            members,
                            data,
                            data_fields,
                            objects,
                            data,
                            obj_fields,
                            data_fields,
                            |_, d| d,
                            &mut dsu,
                            posting_bytes,
                            budget,
                            parallel,
                            bound,
                            visit,
                        );
                    }
                }
            }
        }
    }

    // Fallback: dense member-pair scan pruned by the temporary DSU so at most `m - 1`
    // spanning edges are emitted even without an optional posting index.
    #[cfg(test)]
    key_match_test_hooks::record_dense_fallback();
    for i in 0..members.len() {
        if dsu.components <= 1 {
            break;
        }
        let a = members[i];
        let (a_objects, a_data) = (
            owned(objects, a, |r| obj_fields(r).0),
            owned(data, a, |r| data_fields(r).0),
        );
        if (non_univ_obj > 0 && a_objects.is_empty()) || (non_univ_data > 0 && a_data.is_empty()) {
            continue;
        }
        for (j, &b) in members.iter().enumerate().skip(i + 1) {
            key_poll(bound)?;
            if dsu.find(i) == dsu.find(j) {
                continue;
            }
            if already_merged(view, a, b) {
                dsu.union(i, j);
                if dsu.components <= 1 {
                    break;
                }
                continue;
            }
            let (b_objects, b_data) = (
                owned(objects, b, |r| obj_fields(r).0),
                owned(data, b, |r| data_fields(r).0),
            );
            if (non_univ_obj > 0 && b_objects.is_empty())
                || (non_univ_data > 0 && b_data.is_empty())
            {
                continue;
            }
            #[cfg(test)]
            key_match_test_hooks::record_pair_check();
            match visit(a, b, a_objects, a_data, b_objects, b_data, false)? {
                EmitControl::Matched => {
                    dsu.union(i, j);
                    if dsu.components <= 1 {
                        break;
                    }
                }
                EmitControl::NoMatch => {}
                EmitControl::RetryWithoutPosting => unreachable!(),
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn key_matches_with_deps<'r, 'b, 'a>(
    ix: &Index,
    view: &dyn View,
    key: &super::index::Key,
    live: usize,
    reporter: Reporter<'r>,
    budget: Option<&'b super::WorldBudget<'a>>,
    parallel: bool,
    real_deps: &mut Vec<Ex>,
    ctx_deps: &mut Vec<Ex>,
    mut emit: impl FnMut(Ex, Ex, &[Ex], &[Ex], bool) -> Result<EmitControl, Halt>,
) -> Result<bool, Halt> {
    let report = |delta| reporter.tell(delta);
    let bound: &(dyn Fn(isize) -> bool + Sync) = match reporter {
        Reporter::Callback(bound) => bound,
        Reporter::NamedDomain(_) => &report,
    };
    let count = key_member_count(ix, view, key.class, bound)?;
    if count < 2 {
        return Ok(true);
    }
    let mut members = KeyStorage::with_live(count, 0, live, reporter)?;
    for &individual in &ix.nominals {
        key_poll(bound)?;
        if key_member(ix, view, individual, key.class) {
            members.push(individual)?;
        }
    }
    members.rows.sort_unstable();
    let mut count = 0;
    key_sources(ix, view, &members.rows, bound, |_| key_add(&mut count, 1))?;
    let mut sources = KeyStorage::with_live(
        count,
        0,
        key_live(&[live, members._scratch.bytes])?,
        reporter,
    )?;
    key_sources(ix, view, &members.rows, bound, |row| sources.push(row))?;
    sources.rows.sort_unstable();
    let (mut object_count, mut data_count, mut data_payload) = (0, 0, 0);
    key_records_with_ctx(
        ix,
        view,
        key,
        &sources.rows,
        bound,
        |_| key_add(&mut object_count, 1),
        |_, _, value, _| {
            key_add(&mut data_count, 1)?;
            key_add(&mut data_payload, key_value_copy_bytes(value)?)
        },
    )?;
    let held = key_live(&[live, members._scratch.bytes, sources._scratch.bytes])?;
    let mut objects = KeyStorage::with_live(object_count, 0, held, reporter)?;
    let mut data = KeyStorage::with_live(
        data_count,
        data_payload,
        key_live(&[held, objects._scratch.bytes])?,
        reporter,
    )?;
    key_records_with_ctx(
        ix,
        view,
        key,
        &sources.rows,
        bound,
        |row| objects.push(row),
        |individual, role, value, src| data.push((individual, role, value.clone(), src)),
    )?;
    objects
        .rows
        .sort_unstable_by(|x, y| x.0.cmp(&y.0).then_with(|| x.2.cmp(&y.2)));
    data.rows
        .sort_unstable_by(|x, y| x.0.cmp(&y.0).then_with(|| x.2.cmp(&y.2)));
    let held_all = key_live(&[held, objects._scratch.bytes, data._scratch.bytes])?;
    for_each_key_forest_edge(
        ix,
        view,
        key,
        &members.rows,
        &sources.rows,
        &objects.rows,
        &data.rows,
        |row| (row.0, row.1, &row.2),
        |row| (row.0, row.1, &row.2),
        held_all,
        reporter,
        budget,
        parallel,
        bound,
        |a, b, a_objects, a_data, b_objects, b_data, posting_live| {
            let mut matches = true;
            real_deps.clear();
            real_deps.push(a);
            real_deps.push(b);
            ctx_deps.clear();
            for &role in &key.objects {
                key_poll(bound)?;
                if ix.is_universal(role) {
                    continue;
                }
                let mut found = None;
                for &(_, r, target, src_a, t_a) in a_objects {
                    key_poll(bound)?;
                    if !ix.roles.sub(r, role) {
                        continue;
                    }
                    for &(_, s, shared, src_b, t_b) in b_objects {
                        key_poll(bound)?;
                        if shared == target && ix.roles.sub(s, role) {
                            found = Some((src_a, t_a, src_b, t_b));
                            break;
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                if let Some((src_a, t_a, src_b, t_b)) = found {
                    real_deps.push(src_a);
                    real_deps.push(src_b);
                    ctx_deps.push(t_a);
                    ctx_deps.push(t_b);
                } else {
                    matches = false;
                    break;
                }
            }
            if !matches {
                return Ok(EmitControl::NoMatch);
            }
            for &role in &key.data {
                key_poll(bound)?;
                if ix.is_universal(role) {
                    continue;
                }
                let mut found = None;
                for (_, r, value, src_a) in a_data {
                    key_poll(bound)?;
                    if !ix.roles.sub(*r, role) {
                        continue;
                    }
                    for (_, s, shared, src_b) in b_data {
                        key_poll(bound)?;
                        if shared == value && ix.roles.sub(*s, role) {
                            found = Some((*src_a, *src_b));
                            break;
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                if let Some((src_a, src_b)) = found {
                    real_deps.push(src_a);
                    real_deps.push(src_b);
                } else {
                    matches = false;
                    break;
                }
            }
            if matches {
                real_deps.sort_unstable();
                real_deps.dedup();
                ctx_deps.sort_unstable();
                ctx_deps.dedup();
                return emit(
                    a,
                    b,
                    real_deps.as_slice(),
                    ctx_deps.as_slice(),
                    posting_live,
                );
            }
            Ok(EmitControl::NoMatch)
        },
    )
}

fn key_merges_reported<'a>(
    ix: &Index,
    view: &dyn View,
    reporter: Reporter<'a>,
) -> Result<KeyMerges<'a>, Halt> {
    let (budget, parallel) = match reporter {
        Reporter::Callback(_) => (None, false),
        Reporter::NamedDomain(budget) => (Some(budget), budget.limits.threads != 1),
    };
    key_merges_reported_with_budget(ix, view, reporter, budget, parallel)
}

fn key_merges_reported_with_budget<'a>(
    ix: &Index,
    view: &dyn View,
    reporter: Reporter<'a>,
    budget: Option<&super::WorldBudget<'a>>,
    parallel: bool,
) -> Result<KeyMerges<'a>, Halt> {
    // The global fixpoint and each conditional world are stable while this routine
    // reads them. The first pass counts the pairs each key actually merges, so that the
    // returned storage is admitted for those pairs only, and not for every pair of key
    // members. The second pass repeats the matching and keeps the pairs. This doubles
    // the key work in exchange for storage that grows with the merges found.
    let mut found = 0;
    for key in &ix.keys {
        key_matches(ix, view, key, 0, reporter, budget, parallel, |_| {
            key_add(&mut found, 1)
        })?;
    }
    let mut pairs = KeyStorage::new(found, reporter)?;
    let live = pairs._scratch.bytes;
    for key in &ix.keys {
        key_matches(ix, view, key, live, reporter, budget, parallel, |pair| {
            pairs.push(pair)
        })?;
    }
    pairs.rows.sort_unstable();
    pairs.rows.dedup();
    Ok(KeyMerges { pairs })
}

/// The rows of `rows`, sorted by owner, that `owner` has.
fn owned<T>(rows: &[T], owner: Ex, of: impl Fn(&T) -> Ex) -> &[T] {
    let start = rows.partition_point(|row| of(row) < owner);
    let len = rows[start..].partition_point(|row| of(row) == owner);
    &rows[start..start + len]
}

/// Emits each pair of members of `key` that the key merges. `live` is the storage the
/// caller already holds, so that each admission here counts it.
#[allow(clippy::too_many_arguments)]
fn key_matches<'r, 'b, 'a>(
    ix: &Index,
    view: &dyn View,
    key: &super::index::Key,
    live: usize,
    reporter: Reporter<'r>,
    budget: Option<&'b super::WorldBudget<'a>>,
    parallel: bool,
    mut emit: impl FnMut((Ex, Ex)) -> Result<(), Halt>,
) -> Result<(), Halt> {
    let report = |delta| reporter.tell(delta);
    let bound: &(dyn Fn(isize) -> bool + Sync) = match reporter {
        Reporter::Callback(bound) => bound,
        Reporter::NamedDomain(_) => &report,
    };
    let count = key_member_count(ix, view, key.class, bound)?;
    if count < 2 {
        return Ok(());
    }
    let mut members = KeyStorage::with_live(count, 0, live, reporter)?;
    for &individual in &ix.nominals {
        key_poll(bound)?;
        if key_member(ix, view, individual, key.class) {
            members.push(individual)?;
        }
    }
    members.rows.sort_unstable();
    let mut count = 0;
    key_sources(ix, view, &members.rows, bound, |_| key_add(&mut count, 1))?;
    let mut sources = KeyStorage::with_live(
        count,
        0,
        key_live(&[live, members._scratch.bytes])?,
        reporter,
    )?;
    key_sources(ix, view, &members.rows, bound, |row| sources.push(row))?;
    sources.rows.sort_unstable();
    let (mut object_count, mut data_count, mut data_payload) = (0, 0, 0);
    key_records(
        ix,
        view,
        key,
        &sources.rows,
        bound,
        |_| key_add(&mut object_count, 1),
        |_, _, value| {
            key_add(&mut data_count, 1)?;
            key_add(&mut data_payload, key_value_copy_bytes(value)?)
        },
    )?;
    let held = key_live(&[live, members._scratch.bytes, sources._scratch.bytes])?;
    let mut objects = KeyStorage::with_live(object_count, 0, held, reporter)?;
    let mut data = KeyStorage::with_live(
        data_count,
        data_payload,
        key_live(&[held, objects._scratch.bytes])?,
        reporter,
    )?;
    key_records(
        ix,
        view,
        key,
        &sources.rows,
        bound,
        |row| objects.push(row),
        |individual, role, value| data.push((individual, role, value.clone())),
    )?;
    // Grouped by (owner, value), a pair reads only the records of its two members. The
    // sorts are in place and allocate nothing.
    objects
        .rows
        .sort_unstable_by(|x, y| x.0.cmp(&y.0).then_with(|| x.2.cmp(&y.2)));
    data.rows
        .sort_unstable_by(|x, y| x.0.cmp(&y.0).then_with(|| x.2.cmp(&y.2)));
    let held_all = key_live(&[held, objects._scratch.bytes, data._scratch.bytes])?;
    let _ = for_each_key_forest_edge(
        ix,
        view,
        key,
        &members.rows,
        &sources.rows,
        &objects.rows,
        &data.rows,
        |row| (row.0, row.1, &row.2),
        |row| (row.0, row.1, &row.2),
        held_all,
        reporter,
        budget,
        parallel,
        bound,
        |a, b, a_objects, a_data, b_objects, b_data, _posting_live| {
            let mut matches = true;
            for &role in &key.objects {
                key_poll(bound)?;
                if ix.is_universal(role) {
                    continue;
                }
                let mut found = false;
                for &(_, r, target) in a_objects {
                    key_poll(bound)?;
                    if !ix.roles.sub(r, role) {
                        continue;
                    }
                    for &(_, s, shared) in b_objects {
                        key_poll(bound)?;
                        if shared == target && ix.roles.sub(s, role) {
                            found = true;
                            break;
                        }
                    }
                    if found {
                        break;
                    }
                }
                if !found {
                    matches = false;
                    break;
                }
            }
            if !matches {
                return Ok(EmitControl::NoMatch);
            }
            for &role in &key.data {
                key_poll(bound)?;
                if ix.is_universal(role) {
                    continue;
                }
                let mut found = false;
                for (_, r, value) in a_data {
                    key_poll(bound)?;
                    if !ix.roles.sub(*r, role) {
                        continue;
                    }
                    for (_, s, shared) in b_data {
                        key_poll(bound)?;
                        if shared == value && ix.roles.sub(*s, role) {
                            found = true;
                            break;
                        }
                    }
                    if found {
                        break;
                    }
                }
                if !found {
                    matches = false;
                    break;
                }
            }
            if matches {
                emit((a, b))?;
                return Ok(EmitControl::Matched);
            }
            Ok(EmitControl::NoMatch)
        },
    )?;
    Ok(())
}

/// What a context that derives an individual knows, which the individual lacks when the
/// context is a witness.
struct Knows {
    subs: Vec<Ex>,
    succ: Vec<(Role, Ex)>,
    loops: Vec<Role>,
    noms: Vec<Ex>,
}

/// The witnesses: the contexts that are not real, derive an individual and know more
/// than it, or give a fact of a universal role that is not global. An intersection
/// among the subsumers adds nothing beyond its operands, which are subsumers too, so
/// only the other subsumers count.
pub fn witnesses(
    ix: &Index,
    ctx: &Contexts,
    dynamic: Option<&Dynamic>,
    universal: &[Ex],
) -> Vec<Ex> {
    let view = GlobalAll { ctx, dynamic };
    let horn = ix.horn.is_some();
    let mut out = Vec::new();
    for e in 0..view.len() as Ex {
        // what the context knows: its subsumers, and in a run with the Horn rules its
        // Horn successors and loops, which the individual takes from it when it is real
        let mut mine: Option<Knows> = None;
        let mut universal_witness = false;
        let mut counted = false;
        view.with(e, &mut |st, real| {
            if real || st.bottom {
                return;
            }
            // an at-most restriction of a singular context counts the context, and R7
            // identifies it with another predecessor only where it has an instance
            counted = horn && st.extra.as_ref().is_some_and(|x| x.horn.counted);
            if !st.noms().is_empty() {
                let subs = st
                    .subs
                    .iter()
                    .copied()
                    .filter(|&s| !matches!(ix.head(s).node, Node::Conj(..)))
                    .collect();
                let (succ, loops) = if horn {
                    let succ = st
                        .extra
                        .as_ref()
                        .map_or(Vec::new(), |x| x.horn.succ.list.to_vec());
                    (succ, st.loops.clone())
                } else {
                    (Vec::new(), Vec::new())
                };
                mine = Some(Knows {
                    subs,
                    succ,
                    loops,
                    noms: st.noms().to_vec(),
                });
            }
            universal_witness = ix
                .universal
                .iter()
                .any(|&(f, x)| !universal.contains(&x) && st.subs.contains(&f));
        });
        let more = mine.is_some_and(
            |Knows {
                 subs,
                 succ,
                 loops,
                 noms,
             }| {
                noms.iter().any(|&n| {
                    let mut more = true;
                    view.with(n, &mut |st, _| {
                        more = !st.bottom
                            && (subs.iter().any(|s| !st.subs.contains(s))
                                || loops.iter().any(|l| !st.loops.contains(l))
                                || succ.iter().any(|s| {
                                    !st.extra.as_ref().is_some_and(|x| {
                                        x.horn.succ.contains(s)
                                            || super::horn_rules::covered(ix, &x.horn, s.0, s.1)
                                    })
                                }));
                    });
                    more
                })
            },
        );
        if more || universal_witness || counted {
            out.push(e);
        }
    }
    out
}

/// The named classes whose contexts reach one of `from` through links, `from` included,
/// which are not unsatisfiable, sorted.
pub fn reaching(ix: &Index, ctx: &Contexts, dynamic: Option<&Dynamic>, from: &[Ex]) -> Vec<Ex> {
    let view = GlobalAll { ctx, dynamic };
    let mut seen: FxHashSet<Ex> = from.iter().copied().collect();
    let mut stack: Vec<Ex> = from.to_vec();
    let mut out = Vec::new();
    while let Some(e) = stack.pop() {
        let mut next = Vec::new();
        let mut keep = false;
        view.with(e, &mut |st, _| {
            keep =
                !st.bottom && (e as usize) < ctx.len() && matches!(ix.head(e).node, Node::Class(_));
            for (_, srcs) in &st.back {
                next.extend(srcs.list.iter().copied());
            }
        });
        if keep {
            out.push(e);
        }
        for s in next {
            if seen.insert(s) {
                stack.push(s);
            }
        }
    }
    out.sort_unstable();
    out
}

/// One context in a world.
#[derive(Default)]
struct Slot {
    real: bool,
    /// the world's copy of the state, made when a conclusion the global state lacks
    /// arrives
    st: Option<State>,
    todo: Vec<Concl>,
    queued: bool,
}

/// Owns the estimate reported for a world's private state.
struct WorldDebit<'a> {
    reporter: Reporter<'a>,
    reported: Cell<usize>,
}

impl Drop for WorldDebit<'_> {
    fn drop(&mut self) {
        match self.reporter {
            Reporter::Callback(_) => {}
            Reporter::NamedDomain(budget) => budget.retire(self.reported.get() as isize),
        }
    }
}

/// A world over the global contexts, in which one class has an instance.
pub struct World<'a> {
    ix: &'a Index,
    ctx: &'a Contexts,
    /// the contexts of conjunctions of the global saturation, which no world changes
    dynamic: Option<&'a Dynamic>,
    /// the contexts of conjunctions this world's Horn rules create, with ids above the
    /// global table's (F24, "The Horn rules with individuals")
    local: std::sync::Arc<Dynamic>,
    /// the facts of universal roles of the global state
    global_universal: &'a [Ex],
    /// the contexts that are real in the global state
    global_real: &'a [Ex],
    slots: FxHashMap<Ex, Slot>,
    queue: Vec<Ex>,
    /// the real contexts of the global state whose backward links a world walked to wake
    /// the lazy contexts of a run that deferred the states of the automata
    defer_seen: FxHashSet<Ex>,
    pending: Vec<(Ex, Concl)>,
    /// the facts of universal roles that hold in this world alone
    universal: Vec<Ex>,
    /// the bytes of the copies, the slots and the stored conclusions
    held: Cell<usize>,
    /// the messages waiting in the slots' to-do lists
    waiting: usize,
    applied: usize,
    halted: bool,
    halt_reason: Option<Halt>,
    #[cfg(test)]
    retirement_witness: Option<retirement_tests::Witness<'a>>,
    // Every field that owns private allocations must precede the estimate's owner.
    debit: WorldDebit<'a>,
}

/// The conclusions a world applies between checks of its bound.
const CHECK_EVERY: usize = 1024;
/// The bytes counted for a slot.
const SLOT_BYTES: usize = 64;
/// The bytes counted for one visited context in [`World::defer_seen`].
const DEFER_SEEN_BYTES: usize = 8;

struct WorldSink<'b> {
    me: Ex,
    local: &'b mut Vec<Concl>,
    out: &'b mut Vec<(Ex, Concl)>,
    reporter: Reporter<'b>,
    data_growth: &'b Cell<isize>,
    halted: &'b Cell<bool>,
    overflow: &'b Cell<bool>,
    ctx_len: usize,
    dynamic: Option<&'b Dynamic>,
    table: std::sync::Arc<Dynamic>,
    /// the messages in the buffers that the bound has been charged for, and the bytes of
    /// that charge, which a checkpoint folds into what the world reported and the
    /// activation's end releases
    grown: &'b Cell<usize>,
    charged: &'b Cell<isize>,
}

/// The activation owns all posted bytes that have yet to move into the world's debit.
struct ActivationDebit<'a> {
    budget: &'a super::WorldBudget<'a>,
    data_growth: &'a Cell<isize>,
    charged: &'a Cell<isize>,
}

impl Drop for ActivationDebit<'_> {
    fn drop(&mut self) {
        let delta = self.data_growth.get().wrapping_add(self.charged.get());
        self.budget.retire(delta);
    }
}

/// The messages a world's sink buffers between two charges of their bytes.
const CHARGE_EVERY: usize = 1024;

impl WorldSink<'_> {
    /// A message was pushed: once the buffers hold [`CHARGE_EVERY`] messages more than
    /// the bound was charged for, the growth is charged, so that a rule whose one
    /// inference sends many messages, such as R7 of the Horn rules with individuals, is
    /// admitted as it grows. The charge follows the live buffers, not the messages sent.
    fn grew(&self) {
        let live = self.local.len() + self.out.len();
        let base = self.grown.get();
        if live >= base + CHARGE_EVERY {
            let bytes = ((live - base) * std::mem::size_of::<(Ex, Concl)>()) as isize;
            self.grown.set(live);
            let charged = self.charged.get() + bytes;
            if !self
                .reporter
                .tell_owned(bytes, || self.charged.set(charged))
            {
                self.halted.set(true);
            }
        }
    }
}

/// RAII guard for an in-flight positive delta reported to a world's `bound` callback.
/// Retires `-delta` on refusal OR callback panic so `WorldBudget.held` never leaks.
struct WorldDeltaGuard<'b> {
    bound: &'b (dyn Fn(isize) -> bool + Sync),
    delta: isize,
}

impl Drop for WorldDeltaGuard<'_> {
    fn drop(&mut self) {
        if self.delta != 0 {
            let back = std::mem::take(&mut self.delta);
            (self.bound)(-back);
        }
    }
}

/// Flushes an activation's retained `data_growth` into `World::{held, reported}` and
/// refunds buffered message charges on BOTH normal activation exit and panic unwind.
///
/// Order is explicit: `data_growth` transfers to `held`/`reported` BEFORE calling
/// `(self.bound)(-charged)` so that if the negative message-refund call itself panics on
/// cancellation, `World::drop` still releases earlier retained local debits cleanly.
struct ActivationFlushGuard<'a> {
    held: &'a Cell<usize>,
    reported: &'a Cell<usize>,
    bound: &'a (dyn Fn(isize) -> bool + Sync),
    data_growth: &'a Cell<isize>,
    charged: &'a Cell<isize>,
}

impl Drop for ActivationFlushGuard<'_> {
    fn drop(&mut self) {
        let dg = self.data_growth.replace(0);
        if dg != 0 {
            self.held.set(self.held.get().saturating_add_signed(dg));
            self.reported
                .set(self.reported.get().saturating_add_signed(dg));
        }
        let ch = self.charged.replace(0);
        if ch != 0 {
            (self.bound)(-ch);
        }
    }
}

impl Sink for WorldSink<'_> {
    fn insert_sub(&mut self, subs: &mut super::saturate::Subs, d: Ex) -> bool {
        let Some((growth, overlap)) = subs.page_promotion(d) else {
            return subs.insert(d);
        };
        // The copied page is part of the clone debit. Hold the entire new
        // table alongside it, then transfer only net growth to the world.
        let total = growth.saturating_add(overlap);
        if !self.reserve_data(total) {
            return false;
        }
        let stored = subs.insert(d);
        self.release_data(if stored { overlap } else { total });
        stored
    }

    fn reserve_data(&mut self, bytes: usize) -> bool {
        if self.halted.get() {
            return false;
        }
        let Ok(add) = isize::try_from(bytes) else {
            self.speculative_overflow();
            return false;
        };
        let Some(next) = self.data_growth.get().checked_add(add) else {
            self.speculative_overflow();
            return false;
        };
        #[cfg(test)]
        if add > 0 {
            super::admission_test::hit(super::admission_test::Point::WorldDataReserve);
        }
        match self.reporter {
            Reporter::Callback(bound) => {
                let mut in_flight = WorldDeltaGuard { bound, delta: add };
                let ok = bound(add);
                if ok {
                    in_flight.delta = 0;
                    self.data_growth.set(next);
                } else {
                    self.halted.set(true);
                }
                ok
            }
            Reporter::NamedDomain(_) => {
                let ok = self.reporter.tell_owned(add, || self.data_growth.set(next));
                if !ok {
                    self.data_growth.set(next - add);
                    self.reporter.retire(add);
                    self.halted.set(true);
                }
                ok
            }
        }
    }
    fn speculative_overflow(&mut self) {
        self.halted.set(true);
        self.overflow.set(true);
    }
    fn retained_overflow(&mut self) {
        self.halted.set(true);
        self.overflow.set(true);
    }
    // what the run's tables keep stays charged after the world's copies go, until the
    // worlds end
    fn keep_shared(&mut self, bytes: usize) {
        if bytes > isize::MAX as usize {
            self.retained_overflow();
        } else if !self.reporter.tell(bytes as isize) {
            self.halted.set(true);
        }
    }
    // `reserve_data` already charged `self.reporter` and added `bytes` to `data_growth`;
    // taking `bytes` out of `data_growth` keeps the bound charged after the world drops.
    fn retain_shared(&mut self, bytes: usize) {
        self.data_growth
            .set(self.data_growth.get() - bytes as isize);
    }
    fn release_data(&mut self, bytes: usize) {
        self.data_growth
            .set(self.data_growth.get() - bytes as isize);
        self.reporter.tell(-(bytes as isize));
    }
    fn go_on(&self) -> bool {
        if !self.halted.get() && !self.reporter.tell(0) {
            self.halted.set(true);
        }
        !self.halted.get()
    }
    fn stopped(&self) -> bool {
        self.halted.get()
    }
    #[cfg(test)]
    fn halt_merge(&self) -> bool {
        false
    }
    #[cfg(test)]
    fn publish_split_stop(&self) -> bool {
        false
    }
    #[cfg(test)]
    fn wake_split_stop(&mut self) {}

    fn top_chain_sub(
        &mut self,
        to: Ex,
        domain: Ex,
        #[cfg(test)] probe: Option<&super::top_chain_diagnostic::Probe>,
    ) -> bool {
        let bytes = size_of::<(Ex, Concl)>() as isize;
        let (Some(charged), Some(grown)) = (
            self.charged.get().checked_add(bytes),
            self.grown.get().checked_add(1),
        ) else {
            self.retained_overflow();
            return false;
        };
        #[cfg(test)]
        super::admission_test::hit(super::admission_test::Point::TopChainWorldMessage);
        if !self.reserve_data(bytes as usize) {
            return false;
        }
        self.data_growth.set(self.data_growth.get() - bytes);
        self.charged.set(charged);
        self.grown.set(grown);
        self.out.push((to, Concl::Sub(domain)));
        #[cfg(test)]
        if let Some(probe) = probe {
            probe
                .world_messages
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        true
    }

    fn send(&mut self, to: Ex, c: Concl) {
        // a halted world's answer is discarded, so its sink keeps nothing more
        if self.halted.get() {
            return;
        }
        if to == self.me && !matches!(c, Concl::Real(_)) {
            self.local.push(c);
        } else {
            self.out.push((to, c));
        }
        self.grew();
    }
    fn me(&mut self, c: Concl) {
        if self.halted.get() {
            return;
        }
        self.local.push(c);
        self.grew();
    }

    fn borrowed_core(&self, e: Ex) -> Option<&[Ex]> {
        if (e as usize) < self.ctx_len {
            None
        } else if let Some(d) = self.dynamic
            && d.holds(e)
        {
            Some(d.core(e))
        } else {
            Some(self.table.core(e))
        }
    }

    fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
        out.clear();
        if let Some(core) = self.borrowed_core(e) {
            out.extend_from_slice(core);
        } else {
            flatten(ix, e, out);
        }
    }

    fn conjunction(&mut self, core: &[Ex]) -> Option<Ex> {
        // Global hit first: zero bytes requested.
        if let Some(e) = self.dynamic.and_then(|d| d.find(core)) {
            return Some(e);
        }
        if self.halted.get() {
            return None;
        }
        struct WorldDynamicBudget<'b> {
            reporter: Reporter<'b>,
            data_growth: &'b Cell<isize>,
            halted: &'b Cell<bool>,
            overflow: &'b Cell<bool>,
        }
        impl super::saturate::DynamicBudget for WorldDynamicBudget<'_> {
            fn admit(&mut self, bytes: usize) -> bool {
                if self.halted.get() {
                    return false;
                }
                let Ok(add) = isize::try_from(bytes) else {
                    self.on_overflow();
                    return false;
                };
                let Some(next) = self.data_growth.get().checked_add(add) else {
                    self.on_overflow();
                    return false;
                };
                match self.reporter {
                    Reporter::Callback(bound) => {
                        let mut in_flight = WorldDeltaGuard { bound, delta: add };
                        let ok = bound(add);
                        if ok {
                            in_flight.delta = 0;
                            self.data_growth.set(next);
                        } else {
                            self.halted.set(true);
                        }
                        ok
                    }
                    Reporter::NamedDomain(_) => {
                        let ok = self.reporter.tell_owned(add, || self.data_growth.set(next));
                        if !ok {
                            self.data_growth.set(next - add);
                            self.reporter.retire(add);
                            self.halted.set(true);
                        }
                        ok
                    }
                }
            }
            fn credit(&mut self, bytes: usize) {
                if bytes > 0 {
                    let sub = bytes as isize;
                    self.data_growth.set(self.data_growth.get() - sub);
                    self.reporter.retire(sub);
                }
            }
            fn on_overflow(&mut self) {
                self.halted.set(true);
                self.overflow.set(true);
            }
        }
        let mut budget = WorldDynamicBudget {
            reporter: self.reporter,
            data_growth: self.data_growth,
            halted: self.halted,
            overflow: self.overflow,
        };
        self.table.intern_with_budget(core, &mut budget)
    }
}

impl World<'_> {
    /// The global state with the global conjunction contexts.
    fn global(&self) -> GlobalAll<'_> {
        GlobalAll {
            ctx: self.ctx,
            dynamic: self.dynamic,
        }
    }

    /// The core of a conjunction context, global or the world's own, or none for a
    /// context of the index.
    fn conjunction_core(&self, e: Ex) -> Option<&[Ex]> {
        if (e as usize) < self.ctx.len() {
            None
        } else if let Some(d) = self.dynamic
            && d.holds(e)
        {
            Some(d.core(e))
        } else {
            Some(self.local.core(e))
        }
    }
}

impl View for World<'_> {
    fn with(&self, e: Ex, f: &mut dyn FnMut(&State, bool)) {
        match self.slots.get(&e) {
            Some(Slot {
                st: Some(st), real, ..
            }) => {
                if st.init {
                    f(st, *real || st.real)
                }
            }
            Some(Slot { real, .. }) => {
                let real = *real;
                self.global().with(e, &mut |st, r| f(st, real || r));
            }
            None => self.global().with(e, f),
        }
    }
    fn len(&self) -> usize {
        self.local.base() as usize + self.local.len()
    }
}

/// Incremental dependency record for a cached conditional world (roadmap item 664).
#[derive(Clone, Debug, Default)]
pub struct WorldDep {
    /// Sorted global contexts that this world read or copied.
    pub used_contexts: Vec<Ex>,
    /// Sorted subsumers derived or held in the world's copied slots, checked against
    /// `changed` on the next run.
    pub used_exprs: Vec<Ex>,
    /// Keys in the index that interacted with any slot of this world.
    pub watched_keys: Vec<super::index::Key>,
    /// Whether any slot of this world had a named individual alias (so an added key
    /// could potentially fire in this world).
    pub touched_named: bool,
    /// Whether this world derived any world-local universal fact.
    pub had_world_universal: bool,
    /// Sorted datatype-checker component ids evaluated in the world's copied slots.
    pub dt_comps: Vec<u32>,
    /// Non-`FINE` `(component, status)` pairs to replay into `ix.dt.sticky` when reused.
    pub dt_sticky: Vec<(u32, u8)>,
}

impl WorldDep {
    /// Heap payload bytes owned by this dependency record (excluding inline `size_of::<WorldDep>()`).
    pub fn heap_bytes(&self) -> usize {
        self.heap_bytes_poll(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Cooperatively polled variant of [`WorldDep::heap_bytes`], ticking `tick` for each
    /// watched key.
    pub fn heap_bytes_poll<E>(
        &self,
        tick: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<usize, E> {
        let mut watched_bytes = 0usize;
        for key in &self.watched_keys {
            tick(1)?;
            watched_bytes = watched_bytes.saturating_add(key.bytes());
        }
        Ok(self
            .used_contexts
            .capacity()
            .saturating_add(self.used_exprs.capacity())
            .saturating_mul(std::mem::size_of::<Ex>())
            .saturating_add(watched_bytes)
            .saturating_add(
                self.watched_keys
                    .capacity()
                    .saturating_sub(self.watched_keys.len())
                    .saturating_mul(std::mem::size_of::<super::index::Key>()),
            )
            .saturating_add(
                self.dt_comps
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.dt_sticky
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u32, u8)>()),
            ))
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<WorldDep>().saturating_add(self.heap_bytes())
    }

    /// Retained heap and inline bytes of `self`, ticking `tick` for each watched key.
    pub fn bytes_poll<E>(&self, tick: &mut impl FnMut(usize) -> Result<(), E>) -> Result<usize, E> {
        Ok(std::mem::size_of::<WorldDep>().saturating_add(self.heap_bytes_poll(tick)?))
    }
}

/// Optional incremental dependency record returned by a world together with its
/// live budget debit (covering `dep.heap_bytes()`) so uncommitted or unwound rows retire
/// automatically strictly after `dep` drops.
pub(super) struct FoundDep<'r, 'a> {
    pub dep: WorldDep,
    pub debit: super::OptionalDebit<'r, 'a>,
}

/// Mandatory world result paired with its pre-admitted `subs` heap debit so
/// `found.subs` drops strictly before `debit` retires its bytes.
pub(super) struct FoundRow<'r, 'a> {
    pub found: Found,
    pub debit: Option<super::MandatoryDebit<'r, 'a>>,
}

/// What a world found of its class: whether it is unsatisfiable, and its subsumers.
pub struct Found {
    pub bottom: bool,
    pub subs: Vec<Ex>,
}

impl<'a> World<'a> {
    #[cfg(test)]
    pub fn new(
        ix: &'a Index,
        ctx: &'a Contexts,
        dynamic: Option<&'a Dynamic>,
        global_universal: &'a [Ex],
        global_real: &'a [Ex],
        bound: &'a (dyn Fn(isize) -> bool + Sync),
    ) -> World<'a> {
        assert!(
            ix.top_chain.is_none(),
            "an active world requires its budget"
        );
        Self::new_reported(
            ix,
            ctx,
            dynamic,
            global_universal,
            global_real,
            Reporter::Callback(bound),
        )
    }

    pub(super) fn new_with_budget(
        ix: &'a Index,
        ctx: &'a Contexts,
        dynamic: Option<&'a Dynamic>,
        global_universal: &'a [Ex],
        global_real: &'a [Ex],
        bound: &'a (dyn Fn(isize) -> bool + Sync),
        budget: &'a super::WorldBudget<'a>,
    ) -> Self {
        let reporter = if ix.top_chain.is_some() {
            Reporter::NamedDomain(budget)
        } else {
            Reporter::Callback(bound)
        };
        Self::new_reported(ix, ctx, dynamic, global_universal, global_real, reporter)
    }

    fn new_reported(
        ix: &'a Index,
        ctx: &'a Contexts,
        dynamic: Option<&'a Dynamic>,
        global_universal: &'a [Ex],
        global_real: &'a [Ex],
        reporter: Reporter<'a>,
    ) -> Self {
        let base = ctx.len() + dynamic.map_or(0, |d| d.len());
        World {
            ix,
            ctx,
            dynamic,
            local: std::sync::Arc::new(Dynamic::new(base as Ex)),
            global_universal,
            global_real,
            slots: FxHashMap::default(),
            queue: Vec::new(),
            defer_seen: FxHashSet::default(),
            pending: Vec::new(),
            universal: Vec::new(),
            held: Cell::new(0),
            waiting: 0,
            applied: 0,
            halted: false,
            halt_reason: None,
            #[cfg(test)]
            retirement_witness: None,
            debit: WorldDebit {
                reporter,
                reported: Cell::new(0),
            },
        }
    }

    /// Tells the bound what the world holds now, its waiting messages included, and
    /// stops the world when the bound refuses. `busy` counts the messages in the buffers
    /// of the context being processed.
    fn checkpoint(&mut self, busy: usize) {
        let used = self.held.get()
            + self.local.unadmitted_bytes()
            + (self.waiting + self.pending.len() + busy) * std::mem::size_of::<(Ex, Concl)>();
        let delta = used as isize - self.debit.reported.get() as isize;
        #[cfg(test)]
        if self.ix.top_chain.is_some() {
            super::admission_test::hit(super::admission_test::Point::TopChainWorldCheckpoint);
        }
        if !self
            .debit
            .reporter
            .tell_owned(delta, || self.debit.reported.set(used))
        {
            self.halted = true;
        }
    }

    fn global_real(&self, e: Ex) -> bool {
        let mut r = false;
        self.global().with(e, &mut |st, _| r = st.real);
        r
    }

    /// Delivers the pending conclusions.
    fn deliver(&mut self) {
        while let Some((to, c)) = self.pending.pop() {
            self.deliver_one(to, c);
            if self.halted {
                break;
            }
        }
    }

    fn admit_slot(&mut self, to: Ex) {
        let (Some(held), Some(reported)) = (
            self.held.get().checked_add(SLOT_BYTES),
            self.debit
                .reported
                .get()
                .checked_add(SLOT_BYTES)
                .filter(|&total| isize::try_from(total).is_ok()),
        ) else {
            self.halt_reason = Some(Halt::Memory(usize::MAX));
            self.halted = true;
            return;
        };
        let reporter = self.debit.reporter;
        let mut debit = Scratch { reporter, bytes: 0 };
        #[cfg(test)]
        super::admission_test::hit(super::admission_test::Point::TopChainWorldDestination);
        #[cfg(test)]
        if let Reporter::NamedDomain(budget) = reporter {
            super::world_retirement_mixed_tests::before_slot_post(budget, to, SLOT_BYTES as isize);
        }
        if !reporter.tell_owned(SLOT_BYTES as isize, || debit.bytes = SLOT_BYTES) {
            self.halted = true;
            return;
        }
        let real = self.global_real(to);
        self.insert_slot(to, real);
        self.held.set(held);
        self.debit.reported.set(reported);
        debit.bytes = 0;
    }

    fn insert_slot(&mut self, to: Ex, real: bool) {
        self.slots.insert(
            to,
            Slot {
                real,
                ..Slot::default()
            },
        );
    }

    /// Activates a context of the global state in the world although no conclusion it
    /// lacks arrives, which [`World::deliver_one`] would drop: a lazy context of a run
    /// that deferred the states of the automata then extends its successors again with
    /// every state ([`super::horn_rules::undefer`]).
    fn wake(&mut self, to: Ex) {
        if !self.slots.contains_key(&to) {
            if self.ix.top_chain.is_some() {
                self.admit_slot(to);
                if self.halted {
                    return;
                }
            } else {
                let real = self.global_real(to);
                self.held.set(self.held.get() + SLOT_BYTES);
                self.insert_slot(to, real);
            }
        }
        let slot = self.slots.get_mut(&to).expect("slot");
        slot.todo.push(Concl::Sub(TOP));
        self.waiting += 1;
        if slot.real && !slot.queued {
            slot.queued = true;
            self.queue.push(to);
        }
    }

    fn deliver_one(&mut self, to: Ex, c: Concl) {
        if !self.slots.contains_key(&to) {
            let top_chain = self.ix.top_chain.is_some();
            if top_chain {
                self.admit_slot(to);
                if self.halted {
                    return;
                }
            } else {
                let real = self.global_real(to);
                self.held.set(self.held.get() + SLOT_BYTES);
                self.insert_slot(to, real);
            }
        }
        if matches!(c, Concl::Real(_)) {
            self.make_real(to);
            return;
        }
        let slot = &self.slots[&to];
        if slot.st.is_none() {
            let mut held = false;
            self.global().with(to, &mut |st, _| held = st.holds(&c));
            if held {
                return;
            }
        }
        let slot = self.slots.get_mut(&to).expect("slot");
        slot.todo.push(c);
        self.waiting += 1;
        if slot.real && !slot.queued {
            slot.queued = true;
            self.queue.push(to);
        }
    }

    /// Walks the `deferring_sources` graph through world-real contexts that have no local
    /// copy yet, charging each visited context to `defer_seen` and waking every lazy one.
    fn wake_deferring_sources(&mut self, mut stack: Vec<Ex>) {
        if stack.is_empty() {
            return;
        }
        let ix = self.ix;
        let global = GlobalAll {
            ctx: self.ctx,
            dynamic: self.dynamic,
        };
        let mut wake: Vec<Ex> = Vec::new();
        let mut work = 0usize;
        while let Some(src) = stack.pop() {
            work += 1;
            if work >= super::horn_rules::POLL {
                work = 0;
                if !self.debit.reporter.tell(0) {
                    self.halted = true;
                    return;
                }
            }
            if self.defer_seen.contains(&src)
                || self.slots.get(&src).is_some_and(|s| s.st.is_some())
            {
                continue;
            }
            let slot_real = self.slots.get(&src).is_some_and(|s| s.real);
            let mut world_real = false;
            let mut lazy = false;
            let mut next = Vec::new();
            global.with(src, &mut |s, real| {
                world_real = real || slot_real;
                if world_real {
                    lazy = super::horn_rules::is_lazy(s);
                    next = super::horn_rules::deferring_sources(ix, src, s);
                }
            });
            if !world_real {
                continue;
            }
            let (Some(held), Some(reported)) = (
                self.held.get().checked_add(DEFER_SEEN_BYTES),
                self.debit
                    .reported
                    .get()
                    .checked_add(DEFER_SEEN_BYTES)
                    .filter(|&total| isize::try_from(total).is_ok()),
            ) else {
                self.halt_reason = Some(Halt::Memory(usize::MAX));
                self.halted = true;
                return;
            };
            if !self
                .debit
                .reporter
                .tell_owned(DEFER_SEEN_BYTES as isize, || {
                    self.debit.reported.set(reported)
                })
            {
                self.halted = true;
                return;
            }
            self.held.set(held);
            self.defer_seen.insert(src);
            if lazy {
                wake.push(src);
            }
            work += next.len();
            stack.extend(next);
        }
        for src in wake {
            self.wake(src);
            if self.halted {
                return;
            }
        }
    }

    /// Makes a context real in the world: its successors become real, and it gives its
    /// individuals what it knows. A context without a copy does this from the global
    /// state, which it reads in place.
    fn make_real(&mut self, e: Ex) {
        let slot = self.slots.get_mut(&e).expect("slot");
        if slot.real {
            return;
        }
        slot.real = true;
        if slot.st.is_some() {
            slot.todo.push(Concl::Real(REAL_ROOT));
            self.waiting += 1;
        } else {
            let ix = self.ix;
            let mut init = false;
            let mut lazy = false;
            let mut defer_srcs: Vec<Ex> = Vec::new();
            let mut out: Vec<(Ex, Concl)> = Vec::new();
            let global = GlobalAll {
                ctx: self.ctx,
                dynamic: self.dynamic,
            };
            let horn = ix.horn.is_some();
            let defer = ix.horn.as_ref().is_some_and(|h| h.defer.is_some());
            global.with(e, &mut |st, _| {
                init = true;
                lazy = horn && super::horn_rules::is_lazy(st);
                if defer {
                    defer_srcs = super::horn_rules::deferring_sources(ix, e, st);
                }
                for &s in &st.subs {
                    if let Node::Exist(r, _) = ix.head(s).node {
                        out.push((ix.head(s).succ, Concl::Real(REAL_ROOT)));
                        if horn && super::horn_rules::real_back_along(ix, r) {
                            out.push((ix.head(s).succ, Concl::RealBack(e)));
                        }
                    }
                }
                // the successors the Horn rules made, which learn that a predecessor is
                // real, and the individuals the context stands for, which take its loops
                // and Horn successors (roadmap item 692)
                if let Some(x) = &st.extra
                    && horn
                {
                    for &(r, n) in &x.horn.succ.list {
                        out.push((n, Concl::Real(REAL_ROOT)));
                        if super::horn_rules::real_back_along(ix, r) {
                            out.push((n, Concl::RealBack(e)));
                        }
                    }
                    for &n in &x.noms {
                        for &l in &st.loops {
                            out.push((n, Concl::Loop(l)));
                        }
                        for &(r, n2) in &x.horn.succ.list {
                            out.push((n, Concl::Succ(r, n2)));
                        }
                    }
                }
                for &n in st.noms() {
                    if st.bottom {
                        out.push((n, Concl::Sub(BOTTOM)));
                    }
                    for &s in &st.subs {
                        out.push((n, Concl::Sub(s)));
                    }
                }
            });
            if !init {
                // a context that the global saturation never reached
                slot.todo.push(Concl::Real(REAL_ROOT));
                self.waiting += 1;
            } else if lazy {
                // a lazy context of a deferring run that becomes real in this world
                // extends its successors again with every state, even if a successor
                // was already copied before this context became real
                slot.todo.push(Concl::Sub(TOP));
                self.waiting += 1;
            }
            self.pending.extend(out);
            if init && defer {
                // even a non-lazy context that becomes real in this world may have been
                // skipped by an earlier wake walk before it became real and can now
                // bridge to a globally-real lazy context along `reads_pred` or
                // `reads_succ`
                self.wake_deferring_sources(defer_srcs);
                if self.halted {
                    return;
                }
            }
        }
        for &x in &self.universal {
            self.pending.push((e, Concl::Sub(x)));
        }
        let slot = self.slots.get_mut(&e).expect("slot");
        if !slot.todo.is_empty() && !slot.queued {
            slot.queued = true;
            self.queue.push(e);
        }
    }

    /// Applies the waiting conclusions of the queued contexts until none is left.
    fn drain(&mut self) {
        self.deliver();
        while let Some(e) = self.queue.pop() {
            if self.halted {
                return;
            }
            let ix = self.ix;
            let data_growth = Cell::new(0isize);
            let charged = Cell::new(0isize);
            let _debit = match self.debit.reporter {
                Reporter::NamedDomain(budget) => Some(ActivationDebit {
                    budget,
                    data_growth: &data_growth,
                    charged: &charged,
                }),
                Reporter::Callback(_) => None,
            };
            let slot = self.slots.get_mut(&e).expect("slot");
            slot.queued = false;
            let mut todo = std::mem::take(&mut slot.todo);
            self.waiting -= todo.len();
            let real = slot.real;
            let mut st = match slot.st.take() {
                Some(st) => st,
                None => {
                    let mut copy = None;
                    let global = GlobalAll {
                        ctx: self.ctx,
                        dynamic: self.dynamic,
                    };
                    global.with(e, &mut |st, _| {
                        let Some(bytes) = CONTEXT_BYTES
                            .checked_add(st.bytes())
                            .filter(|&n| n <= isize::MAX as usize)
                        else {
                            self.halted = true;
                            self.halt_reason = Some(Halt::Memory(usize::MAX));
                            return;
                        };
                        // A clone shares numeric payload, but owns every state container.
                        let reported = self.debit.reported.get() + bytes;
                        if !self
                            .debit
                            .reporter
                            .tell_owned(bytes as isize, || self.debit.reported.set(reported))
                        {
                            self.halted = true;
                            return;
                        }
                        self.held.set(self.held.get() + bytes);
                        copy = Some(st.clone());
                    });
                    if self.halted {
                        return;
                    }
                    let copied = copy.is_some();
                    let mut st = copy.unwrap_or_default();
                    // the world made it real from the global state already
                    st.real |= real && st.init;
                    if !copied {
                        self.held.set(self.held.get() + CONTEXT_BYTES);
                    }
                    // a real context of the global state or this world that a run deferring
                    // the states of the automata left lazy is activated in no world unless
                    // woken, so a state it left out of a successor would never reach this
                    // context here, which can lie further along real contexts that never
                    // held the state: the world walks the backward links through the real
                    // contexts and wakes the lazy ones, each world-real context once
                    if copied {
                        let stack = super::horn_rules::deferring_sources(ix, e, &st);
                        self.wake_deferring_sources(stack);
                        if self.halted {
                            return;
                        }
                    }
                    self.checkpoint(todo.len());
                    st
                }
            };
            let mut local: Vec<Concl> = Vec::new();
            let mut out: Vec<(Ex, Concl)> = Vec::new();
            let data_halted = Cell::new(false);
            let data_overflow = Cell::new(false);
            // the initialization's output is metered from zero, and the incoming
            // messages, which were reported as waiting, raise the mark when they join
            // the buffers below
            let grown = Cell::new(0usize);
            {
                let _flush_guard = match self.debit.reporter {
                    Reporter::Callback(bound) => Some(ActivationFlushGuard {
                        held: &self.held,
                        reported: &self.debit.reported,
                        bound,
                        data_growth: &data_growth,
                        charged: &charged,
                    }),
                    Reporter::NamedDomain(_) => None,
                };
                let core = self.conjunction_core(e).map(|c| c.to_vec());
                let mut sink = WorldSink {
                    me: e,
                    local: &mut local,
                    out: &mut out,
                    reporter: self.debit.reporter,
                    data_growth: &data_growth,
                    halted: &data_halted,
                    overflow: &data_overflow,
                    ctx_len: self.ctx.len(),
                    dynamic: self.dynamic,
                    table: self.local.clone(),
                    grown: &grown,
                    charged: &charged,
                };
                if !st.init {
                    let all: Vec<Ex> = self
                        .global_universal
                        .iter()
                        .chain(&self.universal)
                        .copied()
                        .collect();
                    match &core {
                        Some(core) => init_conjunction(ix, core, &mut st, &all, &mut sink),
                        None => init(ix, e, &mut st, &all, &mut sink),
                    }
                }
                todo.reverse();
                grown.set(grown.get() + todo.len());
                sink.local.append(&mut todo);
                let horn = ix.horn.is_some();
                loop {
                    while let Some(c) = sink.local.pop() {
                        if apply(ix, e, &mut st, c, &mut sink) {
                            self.held.set(self.held.get() + CONCLUSION_BYTES);
                        }
                        self.applied += 1;
                        if data_halted.get() {
                            break;
                        }
                        if self.applied.is_multiple_of(CHECK_EVERY) {
                            // the sink's charge for the buffers counts as reported, so
                            // that the checkpoint charges the buffers once
                            self.debit.reported.set(
                                self.debit
                                    .reported
                                    .get()
                                    .saturating_add_signed(charged.replace(0)),
                            );
                            let busy = sink.local.len() + sink.out.len();
                            grown.set(busy);
                            let used = self.held.get()
                                + self.local.unadmitted_bytes()
                                + (self.waiting + self.pending.len() + busy)
                                    * std::mem::size_of::<(Ex, Concl)>();
                            let delta = used as isize - self.debit.reported.get() as isize;
                            #[cfg(test)]
                            if self.ix.top_chain.is_some() {
                                super::admission_test::hit(
                                    super::admission_test::Point::TopChainWorldCheckpoint,
                                );
                            }
                            if !self
                                .debit
                                .reporter
                                .tell_owned(delta, || self.debit.reported.set(used))
                            {
                                self.halted = true;
                                break;
                            }
                        }
                    }
                    // R3 and R5 of the Horn rules wait for the activation's universals
                    // and at-most restrictions, as in the saturation (roadmap item 692)
                    if data_halted.get() || self.halted || !horn {
                        break;
                    }
                    // a world defers no state of an automaton, so a context that the
                    // saturation left one out of a successor of extends them all again
                    super::horn_rules::undefer(&mut st);
                    if !super::horn_rules::flush(ix, e, &mut st, &mut sink) {
                        break;
                    }
                }
            }
            // the messages charged as they were pushed are released here (or already
            // flushed by `_flush_guard` for callback reporters), and the checkpoint below
            // counts those still waiting
            let top_chain = self.ix.top_chain.is_some();
            if top_chain {
                // The local work is finished or discarded. The outgoing buffer stays
                // owned through the checkpoint and moves to pending only on success.
                drop(local);
                self.debit.reported.set(
                    self.debit
                        .reported
                        .get()
                        .saturating_add_signed(charged.replace(0)),
                );
                let data = data_growth.replace(0);
                self.held.set(self.held.get().saturating_add_signed(data));
                self.debit
                    .reported
                    .set(self.debit.reported.get().saturating_add_signed(data));
            }
            self.halted |= data_halted.get();
            if data_overflow.get() {
                self.halt_reason = Some(Halt::Memory(usize::MAX));
            }
            let slot = self.slots.get_mut(&e).expect("slot");
            slot.st = Some(st);
            // the messages the context sent count until they are delivered, and once
            // they wait in their contexts' to-do lists
            self.checkpoint(out.len());
            if top_chain {
                if self.halted {
                    return;
                }
                debug_assert!(self.pending.is_empty());
                self.pending = out;
            } else {
                self.pending.extend(out);
            }
            self.deliver();
        }
    }

    /// Classifies `class` in its world: the class has an instance, and the world
    /// saturates what follows, with the facts of universal roles and the merges of keys
    /// that hold there.
    #[cfg(test)]
    pub fn classify(self, class: Ex) -> Result<Found, Halt> {
        self.classify_with_dep(class, None, None)
            .map(|(row, _)| row.found)
    }

    /// Like [`World::classify`], pre-admitting `Found::subs` before allocating it and
    /// optionally capturing a pre-admitted [`FoundDep`] dependency record for incremental
    /// EL world reuse (roadmap item 664).
    pub(super) fn classify_with_dep<'r, 'b>(
        mut self,
        class: Ex,
        dep_budget: Option<(&'r super::WorldBudget<'b>, &std::sync::atomic::AtomicBool)>,
        subs_budget: Option<&'r super::WorldBudget<'b>>,
    ) -> Result<(FoundRow<'r, 'b>, Option<FoundDep<'r, 'b>>), Halt> {
        self.pending.push((class, Concl::Real(REAL_ROOT)));
        loop {
            self.drain();
            self.checkpoint(0);
            if self.halted {
                return Err(self.halt_reason.unwrap_or(Halt::Stopped));
            }
            let known: Vec<Ex> = self
                .global_universal
                .iter()
                .chain(&self.universal)
                .copied()
                .collect();
            let reporter = self.debit.reporter;
            // Declare `facts_scratch` BEFORE `facts` so `facts` drops before its ledger
            // debit is retired, and its buffer remains charged across `key_merges_reported`.
            let mut facts_scratch = Scratch { reporter, bytes: 0 };
            let facts = universal_facts_polled(
                self.ix,
                &self,
                &known,
                &mut || {
                    if reporter.tell(0) {
                        Ok(())
                    } else {
                        Err(Halt::Stopped)
                    }
                },
                &mut |out, grow| {
                    let elem = std::mem::size_of::<Ex>();
                    let old_cap = out.capacity();
                    let old_bytes = old_cap.saturating_mul(elem);
                    let new_cap = old_cap.checked_add(grow).ok_or(Halt::Memory(usize::MAX))?;
                    let new_bytes = new_cap
                        .checked_mul(elem)
                        .filter(|&b| b <= isize::MAX as usize)
                        .ok_or(Halt::Memory(usize::MAX))?;
                    let accepted = reporter.tell_owned(new_bytes as isize, || {
                        facts_scratch.bytes = facts_scratch.bytes.saturating_add(new_bytes);
                    });
                    if !accepted {
                        return Err(Halt::Stopped);
                    }
                    out.try_reserve_exact(grow)
                        .map_err(|_| Halt::Memory(usize::MAX))?;
                    if old_bytes > 0 {
                        facts_scratch.bytes = facts_scratch.bytes.saturating_sub(old_bytes);
                        reporter.retire(old_bytes as isize);
                    }
                    Ok(())
                },
            )?;
            let merges = key_merges_reported(self.ix, &self, self.debit.reporter)?;
            if facts.is_empty() && merges.is_empty() {
                break;
            }
            for &x in &facts {
                self.universal.push(x);
                let real: Vec<Ex> = self
                    .slots
                    .iter()
                    .filter(|(_, s)| s.real)
                    .map(|(&e, _)| e)
                    .chain(self.global_real.iter().copied())
                    .collect();
                for e in real {
                    self.pending.push((e, Concl::Sub(x)));
                }
            }
            for &(a, b) in merges.iter() {
                self.pending.push((a, Concl::Sub(b)));
                self.pending.push((b, Concl::Sub(a)));
            }
        }
        // a real context without an instance makes the world inconsistent, and then the
        // class has none
        let clash = self
            .slots
            .values()
            .any(|s| s.real && s.st.as_ref().is_some_and(|st| st.bottom));
        let mut bottom = clash;
        let mut subs_len = 0usize;
        self.with(class, &mut |st, _| {
            bottom |= st.bottom;
            subs_len = st.subs.len();
        });
        if !bottom {
            super::dt_sat::world(self.ix, self.slots.values().filter_map(|s| s.st.as_ref()));
        }
        // Build optional dependency metadata BEFORE allocating `Found::subs` so optional
        // admission never observes uncharged result bytes.
        let dep = if let Some((budget, track_active)) = dep_budget
            && track_active.load(std::sync::atomic::Ordering::Relaxed)
        {
            self.build_dep(class, bottom, budget, track_active)?
        } else {
            None
        };
        let subs_bytes = subs_len
            .checked_mul(std::mem::size_of::<Ex>())
            .ok_or(Halt::Memory(usize::MAX))?;
        // Pre-admit `Found::subs` while `self` still holds its private state. Declare
        // `subs_debit` BEFORE `found` so on any early return or unwind, `found.subs`
        // drops its heap buffer before `subs_debit` retires its bytes.
        let mut subs_debit: Option<super::MandatoryDebit<'r, 'b>> = None;
        let mut found = Found {
            bottom,
            subs: Vec::new(),
        };
        if subs_bytes > 0 {
            let subs_isize = isize::try_from(subs_bytes).map_err(|_| Halt::Memory(usize::MAX))?;
            if let Some(budget) = subs_budget {
                let prev = budget.post(subs_isize);
                let guard = super::MandatoryDebit::new(budget, subs_isize);
                if !budget.check_post(subs_isize, prev) {
                    return Err(Halt::Stopped);
                }
                subs_debit = Some(guard);
            } else {
                let next_reported = self
                    .debit
                    .reported
                    .get()
                    .checked_add(subs_bytes)
                    .filter(|&n| isize::try_from(n).is_ok())
                    .ok_or(Halt::Memory(usize::MAX))?;
                if !self
                    .debit
                    .reporter
                    .tell_owned(subs_isize, || self.debit.reported.set(next_reported))
                {
                    return Err(Halt::Stopped);
                }
            }
            if found.subs.try_reserve_exact(subs_len).is_err() {
                return Err(Halt::Memory(usize::MAX));
            }
            self.with(class, &mut |st, _| {
                found.subs.extend(st.subs.iter().copied());
            });
        }
        #[cfg(test)]
        let ready_reported = self
            .debit
            .reported
            .get()
            .saturating_add(subs_debit.as_ref().map_or(0, |d| d.bytes.max(0) as usize));
        #[cfg(test)]
        if let Some(rules) = &self.ix.top_chain {
            rules.world_ready(class, ready_reported);
        }
        #[cfg(test)]
        if let Reporter::NamedDomain(budget) = self.debit.reporter {
            super::world_retirement_mixed_tests::world_ready(
                budget,
                class,
                ready_reported,
                subs_debit.as_ref().map_or(0, |d| d.bytes),
            );
        }
        #[cfg(test)]
        if let Some(witness) = &self.retirement_witness {
            let state = self.slots[&class].st.as_ref().expect("resident COW slot");
            witness.ready(class, state, &found, self.debit.reported.get());
        }
        // the world's copies go when it does; `FoundRow` retains `subs_debit` until
        // transferred to `FoundWorldChunk` or dropped
        Ok((
            FoundRow {
                found,
                debit: subs_debit,
            },
            dep,
        ))
    }

    fn build_dep<'r, 'b>(
        &self,
        class: Ex,
        bottom: bool,
        budget: &'r super::WorldBudget<'b>,
        track_active: &std::sync::atomic::AtomicBool,
    ) -> Result<Option<FoundDep<'r, 'b>>, Halt> {
        let mut since_poll = 0usize;
        let mut poll_step = |work: usize| -> Result<(), Halt> {
            since_poll = since_poll.saturating_add(work);
            if since_poll >= DEP_POLL_STEP {
                since_poll = 0;
                #[cfg(test)]
                super::el_test_hooks::scan_periodic_poll(
                    super::el_test_hooks::ScanKind::WorldBuildDep,
                );
                if !budget.poll_stop() {
                    return Err(Halt::Stopped);
                }
            }
            Ok(())
        };
        if !budget.poll_stop() {
            return Err(Halt::Stopped);
        }

        // Track watched keys in a compact bitset so scanning `slots × keys` avoids
        // quadratic `watched_keys.contains(key)` comparisons. Declare the debit guard
        // BEFORE `heap_key_bits` so any early return drops the buffer before retiring.
        let key_count = self.ix.keys.len();
        let mut inline_key_bits = [0u64; 4];
        let mut key_bits_debit = super::OptionalDebit::new(budget, 0);
        let mut heap_key_bits: Vec<u64> = Vec::new();
        if key_count > inline_key_bits.len() * 64 {
            let words = key_count.div_ceil(64);
            let bytes = words.saturating_mul(std::mem::size_of::<u64>());
            match budget.try_admit_optional(bytes) {
                super::OptionalAdmit::Accepted => {
                    key_bits_debit.add(bytes);
                }
                super::OptionalAdmit::Refused => {
                    track_active.store(false, std::sync::atomic::Ordering::Relaxed);
                    return Ok(None);
                }
                super::OptionalAdmit::Stopped => return Err(Halt::Stopped),
            }
            if heap_key_bits.try_reserve_exact(words).is_err() {
                track_active.store(false, std::sync::atomic::Ordering::Relaxed);
                return Ok(None);
            }
            heap_key_bits.resize(words, 0);
        }
        let key_bits: &mut [u64] = if heap_key_bits.is_empty() {
            &mut inline_key_bits
        } else {
            heap_key_bits.as_mut_slice()
        };

        // Pass 1: count exact capacities and mark touched keys while polling stop state.
        let mut used_contexts_count = 0usize;
        let mut used_exprs_count = 0usize;
        let mut dt_comps_count = 0usize;
        let mut dt_sticky_count = 0usize;
        let mut touched_named = false;
        let has_dt = self.ix.dt.is_some();
        let global = self.global();
        let mut stop_err = false;
        let global_end = self.local.base();
        for (&e, slot) in &self.slots {
            poll_step(1)?;
            #[cfg(test)]
            super::el_test_hooks::scan_progress(super::el_test_hooks::ScanKind::WorldBuildDep);
            if e < global_end {
                used_contexts_count = used_contexts_count.saturating_add(1);
            }
            if let Some(st) = slot.st.as_ref() {
                used_exprs_count = used_exprs_count.saturating_add(st.subs.len());
                if has_named_alias_polled(self.ix, e, st, &mut poll_step)? {
                    touched_named = true;
                    for (ki, key) in self.ix.keys.iter().enumerate() {
                        poll_step(1)?;
                        let word = &mut key_bits[ki >> 6];
                        let mask = 1u64 << (ki & 63);
                        if (*word & mask) == 0
                            && context_touches_key_polled(self.ix, e, st, key, &mut poll_step)?
                        {
                            *word |= mask;
                        }
                    }
                }
                if has_dt && let Some(x) = st.extra.as_ref() {
                    dt_comps_count = dt_comps_count.saturating_add(x.dt.len());
                    if !bottom && !st.bottom {
                        for s in &x.dt {
                            poll_step(1)?;
                            if s.last != super::dt_sat::FINE {
                                dt_sticky_count = dt_sticky_count.saturating_add(1);
                            }
                        }
                    }
                }
            } else if slot.real {
                global.with(e, &mut |st, _| {
                    if stop_err {
                        return;
                    }
                    match has_named_alias_polled(self.ix, e, st, &mut poll_step) {
                        Ok(true) => {}
                        Ok(false) => return,
                        Err(_) => {
                            stop_err = true;
                            return;
                        }
                    }
                    touched_named = true;
                    for (ki, key) in self.ix.keys.iter().enumerate() {
                        if poll_step(1).is_err() {
                            stop_err = true;
                            return;
                        }
                        let word = &mut key_bits[ki >> 6];
                        let mask = 1u64 << (ki & 63);
                        if (*word & mask) == 0 {
                            match context_touches_key_polled(self.ix, e, st, key, &mut poll_step) {
                                Ok(true) => *word |= mask,
                                Ok(false) => {}
                                Err(_) => {
                                    stop_err = true;
                                    return;
                                }
                            }
                        }
                    }
                });
                if stop_err {
                    return Err(Halt::Stopped);
                }
            }
        }
        #[cfg(test)]
        super::el_test_hooks::scan_pass1_completed(super::el_test_hooks::ScanKind::WorldBuildDep);
        let add_class_ctx = (class as usize) < self.ctx.len() && !self.slots.contains_key(&class);
        if add_class_ctx {
            used_contexts_count = used_contexts_count.saturating_add(1);
        }

        let mut watched_keys_count = 0usize;
        let mut watched_keys_payload = 0usize;
        for (wi, &word) in key_bits.iter().enumerate() {
            poll_step(1)?;
            let mut bits = word;
            while bits != 0 {
                poll_step(1)?;
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let ki = wi * 64 + tz;
                if let Some(key) = self.ix.keys.get(ki) {
                    watched_keys_count = watched_keys_count.saturating_add(1);
                    watched_keys_payload = watched_keys_payload.saturating_add(
                        key.objects
                            .len()
                            .saturating_add(key.data.len())
                            .saturating_mul(std::mem::size_of::<Role>()),
                    );
                }
            }
        }

        // Pre-admit the exact heap buffers owned by `WorldDep` (the inline `WorldDep`
        // slot inside `FoundWorldChunk::deps` is admitted separately by the chunk).
        let Some(dep_heap_bytes) = (|| -> Option<usize> {
            let mut total = used_contexts_count.checked_mul(std::mem::size_of::<Ex>())?;
            total = total.checked_add(used_exprs_count.checked_mul(std::mem::size_of::<Ex>())?)?;
            total = total.checked_add(
                watched_keys_count.checked_mul(std::mem::size_of::<super::index::Key>())?,
            )?;
            total = total.checked_add(watched_keys_payload)?;
            total = total.checked_add(dt_comps_count.checked_mul(std::mem::size_of::<u32>())?)?;
            total = total
                .checked_add(dt_sticky_count.checked_mul(std::mem::size_of::<(u32, u8)>())?)?;
            Some(total)
        })() else {
            track_active.store(false, std::sync::atomic::Ordering::Relaxed);
            return Ok(None);
        };

        // Pre-admit `WorldDep` heap buffers while `self.slots` are still resident and debited.
        let mut dep_debit = super::OptionalDebit::new(budget, 0);
        match budget.try_admit_optional(dep_heap_bytes) {
            super::OptionalAdmit::Accepted => {
                dep_debit.add(dep_heap_bytes);
            }
            super::OptionalAdmit::Refused => {
                track_active.store(false, std::sync::atomic::Ordering::Relaxed);
                return Ok(None);
            }
            super::OptionalAdmit::Stopped => return Err(Halt::Stopped),
        }

        // Pass 2: allocate with exact pre-admitted capacities and populate.
        let mut used_contexts: Vec<Ex> = Vec::new();
        let mut used_exprs: Vec<Ex> = Vec::new();
        let mut watched_keys: Vec<super::index::Key> = Vec::new();
        let mut dt_comps: Vec<u32> = Vec::new();
        let mut dt_sticky: Vec<(u32, u8)> = Vec::new();
        if used_contexts
            .try_reserve_exact(used_contexts_count)
            .is_err()
            || used_exprs.try_reserve_exact(used_exprs_count).is_err()
            || watched_keys.try_reserve_exact(watched_keys_count).is_err()
            || dt_comps.try_reserve_exact(dt_comps_count).is_err()
            || dt_sticky.try_reserve_exact(dt_sticky_count).is_err()
        {
            track_active.store(false, std::sync::atomic::Ordering::Relaxed);
            return Ok(None);
        }

        for (&e, slot) in &self.slots {
            poll_step(1)?;
            #[cfg(test)]
            super::el_test_hooks::scan_progress(super::el_test_hooks::ScanKind::WorldBuildDep);
            if e < global_end {
                used_contexts.push(e);
            }
            if let Some(st) = slot.st.as_ref() {
                for &s in &st.subs {
                    poll_step(1)?;
                    used_exprs.push(s);
                }
                if has_dt && let Some(x) = st.extra.as_ref() {
                    for s in &x.dt {
                        poll_step(1)?;
                        dt_comps.push(s.comp);
                        if !bottom && !st.bottom && s.last != super::dt_sat::FINE {
                            dt_sticky.push((s.comp, s.last));
                        }
                    }
                }
            }
        }
        if add_class_ctx {
            used_contexts.push(class);
        }
        for (wi, &word) in key_bits.iter().enumerate() {
            poll_step(1)?;
            let mut bits = word;
            while bits != 0 {
                poll_step(1)?;
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let ki = wi * 64 + tz;
                if let Some(key) = self.ix.keys.get(ki) {
                    let mut objects = Vec::new();
                    let mut data = Vec::new();
                    if objects.try_reserve_exact(key.objects.len()).is_err()
                        || data.try_reserve_exact(key.data.len()).is_err()
                    {
                        track_active.store(false, std::sync::atomic::Ordering::Relaxed);
                        return Ok(None);
                    }
                    objects.extend_from_slice(&key.objects);
                    data.extend_from_slice(&key.data);
                    watched_keys.push(super::index::Key {
                        class: key.class,
                        objects,
                        data,
                    });
                }
            }
        }
        drop(heap_key_bits);
        key_bits_debit.retire_now();

        if !budget.poll_stop() {
            return Err(Halt::Stopped);
        }
        used_contexts.sort_unstable();
        used_contexts.dedup();
        used_exprs.sort_unstable();
        used_exprs.dedup();
        dt_comps.sort_unstable();
        dt_comps.dedup();
        dt_sticky.sort_unstable_by_key(|&(c, _)| c);
        if dt_sticky.len() > 1 {
            let mut write = 0usize;
            for read in 1..dt_sticky.len() {
                poll_step(1)?;
                if dt_sticky[read].0 == dt_sticky[write].0 {
                    dt_sticky[write].1 = dt_sticky[write].1.max(dt_sticky[read].1);
                } else {
                    write += 1;
                    dt_sticky[write] = dt_sticky[read];
                }
            }
            dt_sticky.truncate(write + 1);
        }
        #[cfg(test)]
        super::el_test_hooks::scan_completed(super::el_test_hooks::ScanKind::WorldBuildDep);
        Ok(Some(FoundDep {
            dep: WorldDep {
                used_contexts,
                used_exprs,
                watched_keys,
                touched_named,
                had_world_universal: !self.universal.is_empty(),
                dt_comps,
                dt_sticky,
            },
            debit: dep_debit,
        }))
    }
}

impl Drop for World<'_> {
    fn drop(&mut self) {
        match self.debit.reporter {
            Reporter::Callback(bound) => {
                let reported = self.debit.reported.get();
                if reported != 0 {
                    // Keep the ordinary callback ahead of field destruction.
                    bound(-(reported as isize));
                }
            }
            Reporter::NamedDomain(_) => {}
        }
    }
}

#[cfg(test)]
#[path = "world_retirement_tests.rs"]
mod retirement_tests;

#[cfg(test)]
mod numeric_resource_tests {
    use super::*;
    use crate::classify::data::{Known, Value};
    use crate::classify::numeric::{Number, tests::measure};
    use crate::classify::{Limits, Saturation};
    use std::sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicIsize, AtomicUsize, Ordering},
    };

    use crate::classify::{
        Error, WorldBudget,
        admission_test::{ChargePanic, Point, with_hook},
        saturate::Totals,
        top_chain_cases::accounting::{Grant, id, prefix, trailing_index},
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Fault {
        Accept,
        Refuse,
        Panic,
        BeforePost,
        AfterPost,
        AfterGrant,
    }

    impl Fault {
        fn unwinds(self) -> bool {
            !matches!(self, Self::Accept | Self::Refuse)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum WorldBoundary {
        TwoRows,
        AfterCheckpoint,
        Destination,
        DestinationWithPending,
    }

    fn check_world_admission(boundary: WorldBoundary, fault: Fault) {
        use std::{
            panic::{AssertUnwindSafe, catch_unwind, panic_any},
            sync::atomic::AtomicBool,
        };

        const BASE: usize = 4096;
        const SIBLING: isize = 128;
        const MESSAGE: usize = size_of::<(Ex, Concl)>();
        assert_eq!(MESSAGE, CONCLUSION_BYTES);

        let (sat, probe) = trailing_index(boundary == WorldBoundary::TwoRows);
        let (tail, source, fence, domain) = (
            id(&sat, "Tail"),
            id(&sat, "Source"),
            id(&sat, "Fence"),
            id(&sat, "D"),
        );
        let r = prefix(&sat);
        let destination = matches!(
            boundary,
            WorldBoundary::Destination | WorldBoundary::DestinationWithPending
        );
        let two_inputs = matches!(
            boundary,
            WorldBoundary::AfterCheckpoint | WorldBoundary::DestinationWithPending
        );
        let grant = Arc::new(Grant::default());
        let armed = Arc::new(AtomicBool::new(false));
        let cancellation_polls = Arc::new(AtomicUsize::new(0));
        let limits = Limits {
            threads: 1,
            cancelled: (fault == Fault::AfterGrant).then(|| {
                let (armed, polls) = (armed.clone(), cancellation_polls.clone());
                let cancelled: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                    if armed.load(Ordering::Relaxed) && polls.fetch_add(1, Ordering::Relaxed) == 0 {
                        panic_any(ChargePanic);
                    }
                    false
                });
                cancelled
            }),
            charge: Some(Arc::new({
                let (grant, armed) = (grant.clone(), armed.clone());
                move |bytes| {
                    let fault = if armed.load(Ordering::Relaxed) {
                        fault
                    } else {
                        Fault::Accept
                    };
                    let ok = grant.request(
                        bytes,
                        if matches!(fault, Fault::Accept | Fault::AfterGrant) {
                            usize::MAX
                        } else {
                            0
                        },
                    );
                    if fault == Fault::Panic {
                        panic_any(ChargePanic);
                    }
                    ok
                }
            })),
            ..Limits::default()
        };
        let charge = limits.charge.as_deref().unwrap() as &(dyn Fn(usize) -> bool + Sync);
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, Some(charge), BASE, &mut totals).unwrap();
        let bound = |delta| budget.tell(delta);
        assert!(budget.tell(SIBLING));

        let frozen: Contexts = (0..sat.ctx.len())
            .map(|_| std::sync::OnceLock::new())
            .collect();
        let mut world = World::new_with_budget(
            sat.index.as_ref().unwrap(),
            &frozen,
            None,
            &[],
            &[],
            &bound,
            &budget,
        );
        let mut todo = vec![Concl::Back(source, r)];
        if two_inputs {
            todo.push(Concl::Back(fence, r));
        }
        let st = State {
            init: true,
            real: true,
            ..State::default()
        };
        world.held.set(SLOT_BYTES + CONTEXT_BYTES + st.bytes());
        world.waiting = todo.len();
        world
            .debit
            .reported
            .set(world.held.get() + world.waiting * MESSAGE);
        let setup = world.debit.reported.get();
        assert!(bound(setup as isize));
        world.slots.insert(
            tail,
            Slot {
                real: true,
                st: Some(st),
                todo,
                queued: true,
            },
        );
        world.queue.push(tail);
        if boundary == WorldBoundary::AfterCheckpoint {
            world.applied = CHECK_EVERY - 1;
        }
        let baseline = BASE + SIBLING as usize + setup;
        assert_eq!(budget.paid.load(Ordering::Relaxed), baseline);
        assert_eq!(
            budget.held.load(Ordering::Relaxed),
            SIBLING + setup as isize
        );
        assert!(!world.slots.contains_key(&source));
        assert!(!world.slots.contains_key(&fence));

        let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let result = with_hook(
            {
                let (events, armed) = (events.clone(), armed.clone());
                let mut messages = 0;
                move |point| match point {
                    Point::TopChainWorldMessage => {
                        messages += 1;
                        events.lock().push(point);
                        if !destination && messages == 2 {
                            armed.store(true, Ordering::Relaxed);
                            if fault == Fault::BeforePost {
                                panic_any(ChargePanic);
                            }
                        }
                    }
                    Point::Observed
                        if fault == Fault::AfterPost && armed.load(Ordering::Relaxed) =>
                    {
                        panic_any(ChargePanic);
                    }
                    Point::TopChainWorldDestination => {
                        events.lock().push(point);
                        armed.store(true, Ordering::Relaxed);
                    }
                    Point::TopChainWorldCheckpoint => events.lock().push(point),
                    _ => {}
                }
            },
            || {
                catch_unwind(AssertUnwindSafe(move || {
                    world.drain();
                    world
                }))
            },
        );

        let expected_events = match boundary {
            WorldBoundary::TwoRows if fault.unwinds() => {
                vec![Point::TopChainWorldMessage, Point::TopChainWorldMessage]
            }
            WorldBoundary::TwoRows => vec![
                Point::TopChainWorldMessage,
                Point::TopChainWorldMessage,
                Point::TopChainWorldCheckpoint,
            ],
            WorldBoundary::AfterCheckpoint => vec![
                Point::TopChainWorldMessage,
                Point::TopChainWorldCheckpoint,
                Point::TopChainWorldMessage,
            ],
            WorldBoundary::Destination => vec![
                Point::TopChainWorldMessage,
                Point::TopChainWorldCheckpoint,
                Point::TopChainWorldDestination,
            ],
            WorldBoundary::DestinationWithPending => vec![
                Point::TopChainWorldMessage,
                Point::TopChainWorldMessage,
                Point::TopChainWorldCheckpoint,
                Point::TopChainWorldDestination,
            ],
        };
        assert_eq!(*events.lock(), expected_events);
        assert!(armed.load(Ordering::Relaxed));
        let sent = if boundary == WorldBoundary::DestinationWithPending {
            2
        } else {
            1
        };
        assert_eq!(probe.world_messages.load(Ordering::Relaxed), sent);
        let fault_bytes = if destination { SLOT_BYTES } else { MESSAGE };
        let mut requests = vec![(BASE, true), (SIBLING as usize, true), (setup, true)];
        requests.extend(std::iter::repeat_n((MESSAGE, true), sent));
        if !matches!(fault, Fault::BeforePost | Fault::AfterPost) {
            requests.push((
                fault_bytes,
                matches!(fault, Fault::Accept | Fault::AfterGrant),
            ));
        }
        assert_eq!(grant.calls(), requests);
        let first_peak = baseline + sent * MESSAGE;
        let full_peak = first_peak + fault_bytes;
        let peak = budget.peak.load(Ordering::Relaxed);
        if fault == Fault::AfterPost {
            assert!((first_peak..=full_peak).contains(&peak));
        } else {
            assert_eq!(
                peak,
                if fault == Fault::BeforePost {
                    first_peak
                } else {
                    full_peak
                }
            );
        }
        let paid = if matches!(fault, Fault::Accept | Fault::AfterGrant) {
            full_peak
        } else {
            first_peak
        };
        assert_eq!(budget.paid.load(Ordering::Relaxed), paid);
        assert_eq!(grant.accepted(), paid);

        match result {
            Ok(world) => {
                assert!(!fault.unwinds());
                let tail_state = world.slots[&tail].st.as_ref().unwrap();
                assert!(tail_state.holds(&Concl::Back(source, r)));
                if fault == Fault::Accept {
                    assert!(budget.stopped().is_ok());
                    assert!(!world.halted);
                    assert_eq!(world.slots[&source].todo, [Concl::Sub(domain)]);
                } else {
                    assert!(
                        matches!(budget.stopped(), Err(Error::Memory { limit: usize::MAX, used }) if used == peak)
                    );
                    assert!(world.halted);
                    assert!(!world.slots.contains_key(&source));
                    assert!(!world.slots.contains_key(&fence));
                    if boundary == WorldBoundary::DestinationWithPending {
                        assert_eq!(world.pending, [(source, Concl::Sub(domain))]);
                    }
                }
                drop(world);
            }
            Err(payload) => {
                assert!(fault.unwinds());
                assert_eq!(payload.downcast_ref::<ChargePanic>(), Some(&ChargePanic));
                if fault == Fault::Panic {
                    assert!(matches!(budget.stopped(), Err(Error::Cancelled)));
                }
            }
        }
        let live = budget.held.load(Ordering::Relaxed);
        let polls = cancellation_polls.load(Ordering::Relaxed);
        eprintln!(
            "world {boundary:?} {fault:?}: live={live} sibling={SIBLING} paid={paid} peak={peak} polls={polls} requests={requests:?}"
        );
        let _ = budget.tell(-SIBLING);
        let after_sibling = budget.held.load(Ordering::Relaxed);
        assert_eq!(
            (live, polls),
            (SIBLING, usize::from(fault == Fault::AfterGrant)),
            "world debit survived {boundary:?} {fault:?} or teardown repolled"
        );
        assert_eq!(after_sibling, 0);
    }

    #[test]
    fn named_domain_activation_debits_retire_on_unwind() {
        check_world_admission(WorldBoundary::TwoRows, Fault::Refuse);
        check_world_admission(WorldBoundary::TwoRows, Fault::Panic);
    }

    #[test]
    fn named_domain_activation_retires_only_untransferred_debits_after_checkpoint() {
        check_world_admission(WorldBoundary::AfterCheckpoint, Fault::Panic);
    }

    #[test]
    fn named_domain_destination_slot_admission_owns_its_debit() {
        check_world_admission(WorldBoundary::Destination, Fault::Accept);
        check_world_admission(WorldBoundary::Destination, Fault::Refuse);
        check_world_admission(WorldBoundary::DestinationWithPending, Fault::Refuse);
        check_world_admission(WorldBoundary::Destination, Fault::Panic);
    }

    #[test]
    fn named_domain_world_prepost_panic_retires_only_the_buffered_debit() {
        check_world_admission(WorldBoundary::TwoRows, Fault::BeforePost);
    }

    #[test]
    fn named_domain_world_posted_debit_is_owned_before_the_caller_grant() {
        check_world_admission(WorldBoundary::TwoRows, Fault::AfterPost);
    }

    #[test]
    fn named_domain_world_cancel_panic_keeps_payment_and_never_repolls_on_drop() {
        check_world_admission(WorldBoundary::TwoRows, Fault::AfterGrant);
    }

    fn key_workspace_fixture(
        individuals: usize,
        edges: usize,
        equal: bool,
    ) -> Vec<crate::model::Axiom> {
        let other = if equal { "7.0" } else { "8.0" };
        let mut text = format!(
            "Prefix(:=<urn:key-workspace:>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Ontology(HasKey(:K () (:d)) ClassAssertion(:K :a) ClassAssertion(:K :b) DataPropertyAssertion(:d :a \"7\"^^xsd:integer) DataPropertyAssertion(:d :b \"{other}\"^^xsd:decimal) "
        );
        for i in 0..individuals {
            text.push_str(&format!("ClassAssertion(:U :u{i}) "));
        }
        for i in 0..edges {
            text.push_str(&format!(
                "ObjectPropertyAssertion(:unrelated :u{} :u{}) ",
                i % individuals,
                (i + 1) % individuals
            ));
        }
        text.push(')');
        crate::ofn_read::parse(&text).unwrap().axioms
    }

    #[test]
    fn conditional_page_promotion_admits_overlap_before_allocating() {
        let ix = Index::default();
        let ctx = Contexts::new();
        let mut global = State::default();
        for x in 10..42 {
            if x == 22 {
                global.subs.promote_page();
            }
            assert!(global.subs.insert(x));
        }
        let (growth, overlap) = global.subs.projected_growth_bytes(1);
        assert_eq!(overlap, global.subs.bytes());
        for case in ["refuse", "cancel", "fit"] {
            let mut private = global.clone();
            let balance = AtomicIsize::new(0);
            let peak = AtomicIsize::new(0);
            let cap = (growth + overlap - usize::from(case == "refuse")) as isize;
            let bound = |delta: isize| {
                let used = balance.fetch_add(delta, Ordering::Relaxed) + delta;
                peak.fetch_max(used, Ordering::Relaxed);
                used <= cap && case != "cancel"
            };
            let world = World::new(&ix, &ctx, None, &[], &[], &bound);
            let retained = Cell::new(0);
            let halted = Cell::new(false);
            let mut sink = WorldSink {
                me: 10,
                local: &mut Vec::new(),
                out: &mut Vec::new(),
                reporter: world.debit.reporter,
                data_growth: &retained,
                halted: &halted,
                overflow: &Cell::new(false),
                ctx_len: ctx.len(),
                dynamic: None,
                table: world.local.clone(),
                grown: &Cell::new(0),
                charged: &Cell::new(0),
            };
            assert!(!apply(&ix, 10, &mut private, Concl::Sub(10), &mut sink));
            assert_eq!(peak.load(Ordering::Relaxed), 0);
            let (stored, sample) =
                measure(|| apply(&ix, 10, &mut private, Concl::Sub(TOP), &mut sink));
            assert_eq!(stored, case == "fit");
            assert_eq!(halted.get(), !stored);
            assert_eq!(peak.load(Ordering::Relaxed) as usize, growth + overlap);
            assert_eq!(
                sample.alloc_events + sample.realloc_events,
                usize::from(stored)
            );
            assert_eq!(private.subs.len(), 32 + usize::from(stored));
            assert_eq!(global.subs.len(), 32);
            assert!(!global.subs.contains(&TOP));
            assert_eq!(retained.get() as usize, growth * usize::from(stored));
            assert_eq!(balance.load(Ordering::Relaxed), retained.get());
            drop(ActivationFlushGuard {
                held: &world.held,
                reported: &world.debit.reported,
                bound: &bound,
                data_growth: &retained,
                charged: sink.charged,
            });
            assert_eq!(retained.get(), 0);
            assert_eq!(world.held.get(), growth * usize::from(stored));
            drop(private);
            drop(world);
            assert_eq!(balance.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn a_world_sink_rolls_back_a_refused_reservation_and_releases_its_own_data() {
        use crate::classify::{Error, WorldBudget, saturate::Totals};

        let ax = owner_axioms("SubClassOf(:A :B)");
        let kinds: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.saturate(&kinds, None, &Limits::default()).unwrap();
        let limits = Limits {
            charge: Some(std::sync::Arc::new(|_| false)),
            ..Limits::default()
        };
        let charge = limits
            .charge
            .as_deref()
            .map(|f| f as &(dyn Fn(usize) -> bool + Sync));
        let mut totals = Totals {
            peak: 4160,
            paid: 4160,
            ..Totals::default()
        };
        let budget = WorldBudget::start(&limits, charge, 4096, &mut totals).unwrap();
        let reports = parking_lot::Mutex::new(Vec::new());
        let bound = |delta| {
            reports.lock().push(delta);
            budget.tell(delta)
        };
        let world = World::new(
            sat.index.as_ref().unwrap(),
            &sat.ctx,
            None,
            &[],
            &[],
            &bound,
        );
        let growth = Cell::new(0);
        let halted = Cell::new(false);
        let mut sink = WorldSink {
            me: 0,
            local: &mut Vec::new(),
            out: &mut Vec::new(),
            reporter: Reporter::Callback(&bound),
            data_growth: &growth,
            halted: &halted,
            overflow: &Cell::new(false),
            ctx_len: sat.ctx.len(),
            dynamic: None,
            table: world.local.clone(),
            grown: &Cell::new(0),
            charged: &Cell::new(0),
        };
        assert!(sink.admit_data(64));
        sink.retain_shared(32);
        assert!(!sink.admit_data(128));
        assert!(halted.get());
        assert_eq!(growth.get(), 32);
        assert_eq!(budget.held.load(Ordering::Relaxed), 64);
        // A later reservation at the halted sink makes no bound report.
        assert!(!sink.admit_data(1));
        sink.release_data(16);
        assert_eq!(growth.get(), 16);
        // The activation transfers only its remaining local debit to the world.
        world
            .debit
            .reported
            .set(world.debit.reported.get() + growth.get() as usize);
        drop(world);
        assert_eq!(budget.held.load(Ordering::Relaxed), 32);
        assert_eq!(*reports.lock(), [64, 128, -128, -16, -16]);
        assert_eq!(
            budget.stopped(),
            Err(Error::Memory {
                limit: usize::MAX,
                used: 4288,
            })
        );
        budget.finish(&mut totals);
        assert_eq!((totals.peak, totals.paid), (4288, 4160));
    }

    #[test]
    fn key_workspace_ignores_unrelated_state() {
        for equal in [false, true] {
            let mut reference = None;
            for individuals in [16, 64, 256] {
                for edges in [0, 64, 256] {
                    let axioms = key_workspace_fixture(individuals, edges, equal);
                    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
                    let mut sat = Saturation::new();
                    let classified = sat.classify(&refs, None, &Limits::default()).unwrap();
                    assert!(classified.complete && sat.excluded().is_empty());
                    let held = AtomicIsize::new(0);
                    let peak = AtomicUsize::new(0);
                    let requests = StdMutex::new([0usize; 32]);
                    let count = AtomicUsize::new(0);
                    let bound = |delta: isize| {
                        held.fetch_add(delta, Ordering::Relaxed);
                        assert!(held.load(Ordering::Relaxed) >= 0);
                        peak.fetch_max(held.load(Ordering::Relaxed) as usize, Ordering::Relaxed);
                        if delta > 0 {
                            let mut all = requests.lock().unwrap();
                            all[count.load(Ordering::Relaxed)] = delta as usize;

                            count.fetch_add(1, Ordering::Relaxed);
                        }
                        true
                    };
                    let ix = sat.index.as_ref().unwrap();
                    let (merges, allocated) = measure(|| key_merges(ix, &Global(&sat.ctx), &bound));
                    let merges = merges.unwrap();
                    assert!(
                        merges.is_empty(),
                        "already saturated keys must have no remaining merges"
                    );
                    assert!(
                        allocated.peak <= peak.load(Ordering::Relaxed),
                        "requested allocations exceeded live admitted scratch"
                    );
                    drop(merges);
                    assert_eq!(held.load(Ordering::Relaxed), 0);
                    let actual = (
                        *requests.lock().unwrap(),
                        count.load(Ordering::Relaxed),
                        peak.load(Ordering::Relaxed),
                    );
                    eprintln!(
                        "key workspace equal={equal} unrelated={individuals}/{edges}: requests={:?} peak={} requested_allocation_peak={}",
                        &actual.0[..actual.1],
                        actual.2,
                        allocated.peak
                    );
                    if let Some(expected) = reference {
                        assert_eq!(
                            actual, expected,
                            "unrelated state changed actual key workspace admission"
                        );
                    }
                    reference = Some(actual);
                }
            }
            assert!(
                reference.unwrap().2 < 64 << 10,
                "two-member key scratch must fit the declared local64KiB ceiling"
            );
        }
    }

    fn owner_axioms(body: &str) -> Vec<crate::model::Axiom> {
        crate::ofn_read::parse(&format!(
            "Prefix(:=<urn:key-owner:>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology({body})"
        )).unwrap().axioms
    }

    type FixtureLedger = Option<(
        std::sync::Weak<crate::classify::numeric::NumericLedger>,
        usize,
    )>;

    fn fixture_ledger(sat: &Saturation, stage: &str) -> FixtureLedger {
        let actual = &sat.index.as_ref().unwrap().numeric_ledger;
        let interner = &sat.interner.ranges.ledger;
        eprintln!(
            "key fixture ledger stage={stage}: index={:?} interner={:?}",
            actual.as_ref().map(|x| (Arc::as_ptr(x), x.bytes())),
            interner.as_ref().map(|x| (Arc::as_ptr(x), x.bytes()))
        );
        match (actual, interner) {
            (None, None) => None,
            (Some(a), Some(b)) => {
                assert!(
                    Arc::ptr_eq(a, b),
                    "{stage}: actual Index/interner ledger roots differ"
                );
                let weak = Arc::downgrade(a);
                assert!(
                    weak.upgrade().is_some(),
                    "{stage}: actual ledger is not live"
                );
                Some((weak, a.bytes()))
            }
            _ => panic!("{stage}: actual Index/interner ledger presence mismatch"),
        }
    }

    fn check_fixture_ledger(
        sat: &Saturation,
        expected: &FixtureLedger,
        stage: &str,
        settled: bool,
    ) {
        match (expected, fixture_ledger(sat, stage)) {
            (None, None) => {}
            (Some((a, bytes)), Some((b, now))) => {
                assert!(
                    a.ptr_eq(&b),
                    "{stage}: reference construction changed the ledger root"
                );
                assert!(
                    a.upgrade().is_some(),
                    "{stage}: retained ledger is not live"
                );
                if settled {
                    assert_eq!(
                        *bytes, now,
                        "{stage}: temporary reference payload did not balance"
                    );
                }
            }
            _ => panic!("{stage}: reference construction changed ledger presence"),
        }
    }

    /// Preserve production key-role indexing and Real seeding while an empty class
    /// prevents the helper from consuming the original key's merge before measurement.
    fn before_keys(body: &str) -> Saturation {
        use crate::model::{AxiomKind, Class, ClassExpression, Entity};
        let original = owner_axioms(body);
        let empty = Class::new("urn:key-owner-fixture:Empty");
        assert!(
            original.iter().all(|a| a
                .signature()
                .iter()
                .all(|e| e.iri().as_str() != empty.as_str())),
            "fixture empty class must be fresh in the entire original signature"
        );
        let nonkey_signature = original
            .iter()
            .filter(|a| !matches!(a.kind, AxiomKind::HasKey(..)))
            .flat_map(|a| a.signature())
            .collect::<std::collections::BTreeSet<_>>();
        let mut key_count = 0;
        for a in &original {
            if let AxiomKind::HasKey(class, objects, data) = &a.kind {
                let ClassExpression::Class(class) = class else {
                    panic!("fixture requires atomic named key classes")
                };
                assert!(*class != Class::thing() && *class != Class::nothing());
                assert!(
                    nonkey_signature.contains(&Entity::Class(class.clone())),
                    "fixture original key class must already occur in nonkey input"
                );
                assert!(!objects.is_empty() || !data.is_empty());
                key_count += 1;
            }
        }
        assert!(key_count > 0);
        let empty_axiom = AxiomKind::SubClassOf(empty.clone().into(), Class::nothing().into());
        let mut shadow = original.clone();
        for a in &mut shadow {
            if let AxiomKind::HasKey(class, _, _) = &mut a.kind {
                *class = empty.clone().into();
            }
        }
        shadow.push(empty_axiom.clone().into());
        let refs = shadow.iter().map(|a| &a.kind).collect::<Vec<_>>();
        let mut sat = Saturation::new();
        let result = sat.classify(&refs, None, &Limits::default()).unwrap();
        assert!(result.complete && result.consistent && sat.excluded().is_empty());
        let empty_id = sat.interner.class_ex(&empty).unwrap();
        assert!(result.taxonomy.is_unsatisfiable(&empty));
        let ix = sat.index.as_ref().unwrap();
        assert_eq!(ix.keys.len(), key_count);
        for key in &ix.keys {
            assert_eq!(key.class, empty_id);
            assert_eq!(
                key_member_count(ix, &Global(&sat.ctx), key.class, &|_| true).unwrap(),
                0,
                "shadow key has a real nonbottom member"
            );
        }
        let a_name = crate::model::NamedIndividual::new("urn:key-owner:a");
        let b_name = crate::model::NamedIndividual::new("urn:key-owner:b");
        assert!(
            sat.interner.individuals.get(&a_name).is_some()
                && sat.interner.individuals.get(&b_name).is_some()
        );
        let a = sat.interner.nominal(&a_name);
        let b = sat.interner.nominal(&b_name);
        for (from, other) in [(a, b), (b, a)] {
            let mut seen = false;
            Global(&sat.ctx).with(from, &mut |st, real| {
                seen = true;
                assert!(
                    real && !st.bottom,
                    "shadow fixture must run production Real seeding"
                );
                assert!(
                    !st.subs.contains(&other),
                    "shadow fixture premerged the measured pair"
                );
            });
            assert!(seen, "shadow fixture lacks the measured nominal context");
        }
        // Inspect the actual production roots before constructing any reference owner.
        let ledger_before = fixture_ledger(&sat, "before reference");
        {
            let snapshot = (
                sat.interner.nodes.clone(),
                sat.interner.roles.clone(),
                sat.interner.vals.clone(),
                sat.interner.met.clone(),
            );
            let unchanged = |it: &crate::classify::index::Interner, stage| {
                assert_eq!(it.nodes, snapshot.0, "{stage}: fixture nodes grew");
                assert_eq!(it.roles, snapshot.1, "{stage}: fixture roles grew");
                assert_eq!(it.vals, snapshot.2, "{stage}: fixture values changed");
                assert_eq!(
                    it.met, snapshot.3,
                    "{stage}: fixture signature flags changed"
                );
            };
            let mut normalized = crate::classify::index::Axioms::default();
            for ax in original
                .iter()
                .map(|a| &a.kind)
                .chain(std::iter::once(&empty_axiom))
            {
                assert!(
                    crate::classify::index::normalize(ax, &mut sat.interner, &mut normalized)
                        .is_none(),
                    "original reference fixture needs unsupported normalization"
                );
            }
            assert!(normalized.horn.is_none() && normalized.dl.is_none());
            unchanged(&sat.interner, "after original normalization");
            check_fixture_ledger(&sat, &ledger_before, "after original normalization", false);
            let reference = Index::build(&normalized, &mut sat.interner, None, &|| false).unwrap();
            unchanged(&sat.interner, "after reference Index build");
            check_fixture_ledger(&sat, &ledger_before, "after reference Index build", false);
            let ix = sat.index.as_mut().unwrap();
            assert_eq!(ix.keys.len(), normalized.keys.len());
            for (shadow, actual) in ix.keys.iter().zip(&normalized.keys) {
                assert_eq!(shadow.class, empty_id);
                assert!(
                    matches!(sat.interner.nodes[actual.class as usize], Node::Class(_)),
                    "restored key must have an already indexed atomic class"
                );
                assert_eq!(
                    shadow.objects, actual.objects,
                    "shadow changed original object roles"
                );
                assert_eq!(
                    shadow.data, actual.data,
                    "shadow changed original data roles"
                );
            }
            ix.keys = normalized.keys.clone();
            ix.assert_key_fixture_equivalent(&reference);
            for name in [
                crate::classify::index::RoleName::Object(crate::model::ObjectProperty::top()),
                crate::classify::index::RoleName::Data(crate::model::DataProperty::top()),
            ] {
                if let Some(role) = sat.interner.role_id(&name) {
                    let which =
                        usize::from(matches!(name, crate::classify::index::RoleName::Data(_)));
                    assert_eq!(
                        ix.tops[which],
                        Some(role),
                        "original top key role was not indexed"
                    );
                    assert!(
                        ix.is_universal(role),
                        "original top key role lacks universal closure"
                    );
                }
            }
            // Drop reference/normalization/value snapshots before owner measurement.
        }
        check_fixture_ledger(&sat, &ledger_before, "after reference owners dropped", true);
        assert_two_real_members(sat.index.as_ref().unwrap(), &Global(&sat.ctx));
        sat
    }
    fn assert_two_real_members(ix: &Index, view: &dyn View) {
        assert!(!ix.keys.is_empty(), "fixture must install its actual keys");
        for key in &ix.keys {
            for &role in key.objects.iter().chain(&key.data) {
                let r = role as usize;
                assert!(
                    r < ix.roles.sup.len()
                        && r < ix.roles.range.len()
                        && r < ix.roles.data_range.len()
                        && r < ix.roles.functional.len()
                        && (ix.roles.inv.is_empty() || r < ix.roles.inv.len()),
                    "key role {role} was not built into the production Index"
                );
                assert!(
                    ix.roles.sup[r].binary_search(&role).is_ok(),
                    "key role lacks self closure"
                );
                if let Some(inverse) = ix.roles.inv(role) {
                    assert!(
                        (inverse as usize) < ix.roles.sup.len(),
                        "key inverse role is out of range"
                    );
                }
            }
            for &top in ix.tops.iter().flatten() {
                assert!(
                    ix.is_universal(top),
                    "indexed top role lacks universal recognition"
                );
            }
            let mut members = 0;
            for &individual in &ix.nominals {
                view.with(individual, &mut |st, real| {
                    if !st.bottom && st.subs.contains(&key.class) {
                        assert!(matches!(ix.head(individual).node, Node::Nominal(_)));
                        assert!(real, "key fixture member lacks the production Real stage");
                        members += 1;
                    }
                });
            }
            assert_eq!(
                members, 2,
                "fixture must expose exactly two real nonbottom key members"
            );
        }
    }
    const OWNER: &str = "ClassAssertion(:K :a) ClassAssertion(:K :b) ObjectPropertyAssertion(:r :a :target) ObjectPropertyAssertion(:r :b :target) DataPropertyAssertion(:d :a \"7\"^^xsd:integer) DataPropertyAssertion(:d :b \"7.0\"^^xsd:decimal) HasKey(:K (:r) (:d))";

    #[test]
    fn key_universal_role_merges_through_full_classifier() {
        let common = "ClassAssertion(:K :a) ClassAssertion(:K :b) ";
        let body = format!(
            "{common} Declaration(ObjectProperty(owl:topObjectProperty)) HasKey(:K (owl:topObjectProperty) ())"
        );
        for threads in [1, 8] {
            // The exact original body uses the full production path, with no fixture helper.
            let axioms = owner_axioms(&body);
            let refs = axioms.iter().map(|a| &a.kind).collect::<Vec<_>>();
            let limits = Limits {
                threads,
                ..Limits::default()
            };
            let mut sat = Saturation::new();
            let result = sat.classify(&refs, None, &limits).unwrap();
            assert!(result.complete && result.consistent && sat.excluded().is_empty());
            assert_eq!(result.consistency, crate::classify::Consistency::Consistent);
            let a = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:a"));
            let b = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:b"));
            let ix = sat.index.as_ref().unwrap();
            let top = sat
                .interner
                .role_id(&crate::classify::index::RoleName::Object(
                    crate::model::ObjectProperty::top(),
                ))
                .unwrap();
            assert_eq!(ix.tops[0], Some(top));
            assert!(ix.is_universal(top));
            assert_two_real_members(ix, &Global(&sat.ctx));
            for (from, other) in [(a, b), (b, a)] {
                let mut merged = false;
                Global(&sat.ctx).with(from, &mut |st, real| {
                    merged = real && !st.bottom && st.subs.contains(&other);
                });
                assert!(
                    merged,
                    "full production universal key did not merge the named pair, threads={threads}"
                );
            }
            let different = owner_axioms(&format!("{body} DifferentIndividuals(:a :b)"));
            let mut classifier = crate::classify::Classifier::of(&different);
            let result = classifier.classify(&limits).unwrap();
            assert!(result.complete && !result.consistent && classifier.excluded().is_empty());
            assert_eq!(
                result.consistency,
                crate::classify::Consistency::Inconsistent
            );
        }
    }

    #[test]
    fn key_workspace_preserves_role_value_and_named_witness_semantics() {
        let common = "ClassAssertion(:K :a) ClassAssertion(:K :b) ";
        // Keep the original invalid input as a strict structural-refusal control:
        // OWL 2 Structural Specification 9.5 requires at least one key property.
        let invalid_body = format!("{common} HasKey(:K () ())");
        let invalid = format!(
            "Prefix(:=<urn:key-owner:>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology(SameIndividual(:RealSeed :RealSeedAlias) {invalid_body})"
        );
        let refused = crate::ofn_read::parse(&invalid).unwrap_err();
        assert_eq!(refused.message, "HasKey needs at least 1 operands, not 0");
        for (body, merges) in [
            (OWNER.to_owned(), true),
            (
                format!(
                    "{common} Declaration(ObjectProperty(owl:topObjectProperty)) HasKey(:K (owl:topObjectProperty) ())"
                ),
                true,
            ),
            (
                format!(
                    "{common} SubObjectPropertyOf(:s :r) ObjectPropertyAssertion(:s :a :target) ObjectPropertyAssertion(:r :b :target) HasKey(:K (:r) ())"
                ),
                true,
            ),
            (
                format!(
                    "{common} ObjectPropertyAssertion(:r :a :ta) ObjectPropertyAssertion(:r :b :tb) SameIndividual(:ta :tb) HasKey(:K (:r) ())"
                ),
                true,
            ),
            (
                format!(
                    "{common} ObjectPropertyAssertion(:r :a :ta) ObjectPropertyAssertion(:r :b :tb) HasKey(:K (:r) ())"
                ),
                false,
            ),
            (
                format!(
                    "{common} ObjectPropertyAssertion(:r :a :t) ObjectPropertyAssertion(:r :b :t) ObjectPropertyAssertion(:s :a :ta) ObjectPropertyAssertion(:s :b :tb) HasKey(:K (:r :s) ())"
                ),
                false,
            ),
            (
                format!(
                    "{common} DataPropertyAssertion(:d :a \"7\"^^xsd:integer) DataPropertyAssertion(:d :b \"7.0\"^^xsd:decimal) DataPropertyAssertion(:e :a \"9\"^^xsd:integer) DataPropertyAssertion(:e :b \"8\"^^xsd:integer) HasKey(:K () (:d :e))"
                ),
                false,
            ),
            (
                format!(
                    "{common} DataPropertyAssertion(:d :a \"7\"^^xsd:integer) DataPropertyAssertion(:d :b \"8\"^^xsd:integer) HasKey(:K () (:d))"
                ),
                false,
            ),
            (
                format!(
                    "{common} DataPropertyAssertion(:d :a \"shared\"^^xsd:string) DataPropertyAssertion(:d :b \"shared\"^^xsd:string) HasKey(:K () (:d)) HasKey(:K () (:d))"
                ),
                true,
            ),
        ] {
            let mut sat = before_keys(&body);
            let a = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:a"));
            let b = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:b"));
            let held = AtomicIsize::new(0);
            let bound = |delta: isize| {
                held.fetch_add(delta, Ordering::Relaxed);
                true
            };
            let ix = sat.index.as_ref().unwrap();
            for conditional in [false, true] {
                let global = Global(&sat.ctx);
                let world = World::new(ix, &sat.ctx, None, &[], &[], &bound);
                let view: &dyn View = if conditional { &world } else { &global };
                assert_two_real_members(ix, view);
                let found = key_merges(ix, view, &bound).unwrap();
                assert_eq!(
                    found.len(),
                    usize::from(merges),
                    "{body}, conditional={conditional}"
                );
                if merges {
                    assert!(found[0] == (a, b) || found[0] == (b, a));
                }
                drop(found);
                assert_eq!(held.load(Ordering::Relaxed), 0);
            }
        }
    }

    #[test]
    fn key_workspace_each_owner_refuses_before_its_allocation_and_releases() {
        let sat = before_keys(OWNER);
        let ix = sat.index.as_ref().unwrap();
        let held = AtomicIsize::new(0);
        let positive = AtomicUsize::new(0);
        let admitted = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            if delta > 0 {
                positive.fetch_add(1, Ordering::Relaxed);
            }
            true
        };
        assert_two_real_members(ix, &Global(&sat.ctx));
        drop(key_merges(ix, &Global(&sat.ctx), &admitted).unwrap());
        let owners = positive.load(Ordering::Relaxed);
        assert_eq!(
            owners, 9,
            "counting members, sources, objects and data, then returned pairs and the same four"
        );
        assert_eq!(held.load(Ordering::Relaxed), 0);
        for deny in 1..=owners {
            let grants = AtomicUsize::new(0);
            let reject = |delta: isize| {
                held.fetch_add(delta, Ordering::Relaxed);
                if delta > 0 {
                    grants.fetch_add(1, Ordering::Relaxed);
                }
                delta <= 0 || grants.load(Ordering::Relaxed) != deny
            };
            assert_two_real_members(ix, &Global(&sat.ctx));
            let (result, allocated) = measure(|| key_merges(ix, &Global(&sat.ctx), &reject));
            assert!(matches!(result, Err(Halt::Stopped)));
            assert_eq!(
                allocated.alloc_events,
                deny - 1,
                "denied owner must not allocate"
            );
            assert_eq!(allocated.realloc_events, 0);
            assert_eq!(allocated.live, 0);
            assert_eq!(held.load(Ordering::Relaxed), 0);
        }
        assert_two_real_members(ix, &Global(&sat.ctx));
        assert_eq!(
            key_merges(ix, &Global(&sat.ctx), &admitted).unwrap().len(),
            1
        );
        assert_eq!(held.load(Ordering::Relaxed), 0);
        assert_two_real_members(ix, &Global(&sat.ctx));
        let cancelled_bound = |_| false;
        let (cancelled, allocated) =
            measure(|| key_merges(ix, &Global(&sat.ctx), &cancelled_bound));
        assert!(matches!(cancelled, Err(Halt::Stopped)));
        assert_eq!(allocated.events, 0);
    }

    #[test]
    fn key_workspace_accounts_string_copies_and_relevant_growth() {
        let value = "s".repeat(100_000);
        let body = format!(
            "ClassAssertion(:K :a) ClassAssertion(:K :b) DataPropertyAssertion(:d :a \"{value}\"^^xsd:string) DataPropertyAssertion(:d :b \"{value}\"^^xsd:string) HasKey(:K () (:d))"
        );
        let sat = before_keys(&body);
        let ix = sat.index.as_ref().unwrap();
        let held = AtomicIsize::new(0);
        let peak = AtomicUsize::new(0);
        let bound = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            peak.fetch_max(
                held.load(Ordering::Relaxed).max(0) as usize,
                Ordering::Relaxed,
            );
            true
        };
        assert_two_real_members(ix, &Global(&sat.ctx));
        let (found, allocations) = measure(|| key_merges(ix, &Global(&sat.ctx), &bound));
        let found = found.unwrap();
        assert_eq!(found.len(), 1);
        assert!(peak.load(Ordering::Relaxed) >= 2 * value.len());
        assert!(allocations.peak <= peak.load(Ordering::Relaxed));
        drop(found);
        assert_eq!(held.load(Ordering::Relaxed), 0);
        let capped = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            delta <= 0 || held.load(Ordering::Relaxed) <= 64 << 10
        };
        assert_two_real_members(ix, &Global(&sat.ctx));
        let (refused, allocations) = measure(|| key_merges(ix, &Global(&sat.ctx), &capped));
        assert!(matches!(refused, Err(Halt::Stopped)));
        assert!(
            allocations.requested_alloc_bytes < value.len(),
            "refused string payload must not be copied"
        );
        assert_eq!(held.load(Ordering::Relaxed), 0);
        assert_two_real_members(ix, &Global(&sat.ctx));
        assert_eq!(key_merges(ix, &Global(&sat.ctx), &bound).unwrap().len(), 1);
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }

    fn classified_keys(body: &str) -> Saturation {
        let axioms = owner_axioms(body);
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let out = sat.classify(&refs, None, &Limits::default()).unwrap();
        assert!(out.complete && out.consistent && sat.excluded().is_empty());
        assert!(!sat.index.as_ref().unwrap().keys.is_empty());
        sat
    }

    #[test]
    fn key_pairs_are_admitted_for_found_merges_not_all_member_pairs() {
        // Many key members without any key value merge nothing, so no storage should
        // grow with the square of the membership.
        let n = 1500;
        let mut body = String::from("ClassAssertion(:K :a) ClassAssertion(:K :b) ");
        for i in 0..n {
            body.push_str(&format!("ClassAssertion(:K :i{i}) "));
        }
        body.push_str("HasKey(:K () (:d))");
        let sat = classified_keys(&body);
        let ix = sat.index.as_ref().unwrap();
        let largest = AtomicUsize::new(0);
        let held = AtomicIsize::new(0);
        let bound = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            largest.fetch_max(delta.max(0) as usize, Ordering::Relaxed);
            true
        };
        let found = key_merges(ix, &Global(&sat.ctx), &bound).unwrap();
        assert!(found.is_empty());
        drop(found);
        assert_eq!(held.load(Ordering::Relaxed), 0);
        let largest = largest.load(Ordering::Relaxed);
        assert!(
            largest < 64 * (n + 2),
            "one admission of {largest} bytes for {n} members without key values"
        );
    }

    #[test]
    fn key_matching_reads_only_the_records_of_each_pair() {
        // Distinct single-valued keys: every pair is compared and none merges. The
        // work per pair is constant, so doubling the members about quadruples the
        // polls, where a scan of every record per pair would make them eightfold.
        let polls = |n: usize| {
            let mut body = String::from(
                "ClassAssertion(:K :a) ClassAssertion(:K :b) DataPropertyAssertion(:d :a \"-1\"^^xsd:integer) DataPropertyAssertion(:d :b \"-2\"^^xsd:integer) ",
            );
            for i in 0..n {
                body.push_str(&format!(
                    "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{i}\"^^xsd:integer) "
                ));
            }
            body.push_str("HasKey(:K () (:d))");
            let sat = classified_keys(&body);
            let ix = sat.index.as_ref().unwrap();
            let polls = AtomicUsize::new(0);
            let bound = |delta: isize| {
                if delta == 0 {
                    polls.fetch_add(1, Ordering::Relaxed);
                }
                true
            };
            assert!(
                key_merges(ix, &Global(&sat.ctx), &bound)
                    .unwrap()
                    .is_empty()
            );
            polls.load(Ordering::Relaxed)
        };
        let (small, large) = (polls(100), polls(200));
        assert!(
            large * 10 < small * 55,
            "polls grew from {small} to {large} when the members doubled"
        );
    }

    #[test]
    fn key_workspace_overflow_is_an_allocation_free_refusal() {
        let overflow_bound = |_| panic!("overflow must precede admission");
        let (result, allocated) =
            measure(|| KeyStorage::<Ex>::new(usize::MAX, Reporter::Callback(&overflow_bound)));
        assert!(matches!(result, Err(Halt::Memory(usize::MAX))));
        assert_eq!(allocated.events, 0);
        let (aggregate, allocated) = measure(|| {
            KeyStorage::<Ex>::with_live(
                1,
                0,
                isize::MAX as usize,
                Reporter::Callback(&overflow_bound),
            )
        });
        assert!(matches!(aggregate, Err(Halt::Memory(usize::MAX))));
        assert_eq!(allocated.events, 0);
        assert!(key_live(&[isize::MAX as usize, 1]).is_err());
    }

    fn fixture() -> Vec<crate::model::Axiom> {
        let n = "170141183460469231731687303715884105728";
        let mut text = format!(
            "Prefix(:=<urn:numeric-world:>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Ontology(FunctionalDataProperty(:d) HasKey(:K () (:d)) ClassAssertion(:K :a) DataPropertyAssertion(:d :a \"{n}\"^^xsd:integer) "
        );
        for i in 0..12 {
            text.push_str(&format!("ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{n}.0\"^^xsd:decimal) SubClassOf(:C{i} ObjectOneOf(:a)) SubClassOf(:C{i} :B{i}) SubClassOf(:C{i} DataHasValue(:d \"{n}\"^^xsd:integer)) "));
        }
        text.push(')');
        crate::ofn_read::parse(&text).unwrap().axioms
    }
    fn shared(value: &DataVal) -> &Arc<crate::classify::numeric::CanonicalBigNumber> {
        let Known::Value(Value::Num(Number::Big(n))) = &value.known else {
            panic!("expected actual large numeric payload")
        };
        n
    }
    use crate::classify::data::DataVal;

    #[test]
    fn interner_index_functional_groups_world_and_keys_share_one_live_payload() {
        let axioms = fixture();
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut expected = None;
        for threads in [1, 4, 8] {
            let mut sat = Saturation::new();
            let out = sat
                .classify(
                    &refs,
                    None,
                    &Limits {
                        threads,
                        ..Limits::default()
                    },
                )
                .unwrap();
            assert!(out.consistent && out.complete);
            assert!(sat.excluded().is_empty());
            assert!(
                !sat.worlds.is_empty(),
                "the fixture must execute conditional worlds"
            );
            if let Some(taxonomy) = &expected {
                assert_eq!(&out.taxonomy, taxonomy);
            } else {
                expected = Some(out.taxonomy.clone());
            }
            let value = sat
                .interner
                .vals
                .iter()
                .find(|v| v.single().is_some())
                .unwrap();
            let payload = shared(value).clone();
            let ledger = sat.interner.ranges.ledger.clone().unwrap();
            let retained = ledger.bytes();
            for value in &sat.index.as_ref().unwrap().vals {
                if value.single().is_some() {
                    assert!(Arc::ptr_eq(shared(value), &payload));
                }
            }
            let mut groups = 0;
            for ctx in sat.ctx.iter().filter_map(|c| c.get()) {
                if let Some(x) = &ctx.st.lock().extra {
                    for g in &x.groups {
                        assert!(Arc::ptr_eq(shared(&g.val), &payload));
                        groups += 1;
                    }
                }
            }
            assert!(groups >= 12);
            assert_eq!(ledger.bytes(), retained);
            // Exercise a real World::drain copy of a globally saturated state with a
            // functional group, rather than testing State::clone in isolation.
            let root = sat
                .interner
                .class(&crate::model::Class::new("urn:numeric-world:C0"));
            let ix = sat.index.as_ref().unwrap();
            let live = AtomicIsize::new(0);
            let bound = |delta: isize| {
                live.fetch_add(delta, Ordering::Relaxed);
                true
            };
            let mut world = World::new(ix, &sat.ctx, None, &[], &[], &bound);
            world.slots.insert(
                root,
                Slot {
                    real: true,
                    todo: vec![Concl::Sub(BOTTOM)],
                    queued: true,
                    ..Slot::default()
                },
            );
            world.queue.push(root);
            world.waiting = 1;
            world.drain();
            let copied = world.slots[&root].st.as_ref().unwrap();
            let copied_group = &copied.extra.as_ref().unwrap().groups[0];
            assert!(Arc::ptr_eq(shared(&copied_group.val), &payload));
            assert_eq!(ledger.bytes(), retained);
            let alias = copied_group.val.clone();
            drop(world);
            assert_eq!(live.load(Ordering::Relaxed), 0);
            drop(payload);
            drop(sat);
            assert_eq!(
                ledger.bytes(),
                retained,
                "actual state alias outlives both accounting roots"
            );
            drop(alias);
            assert!(
                ledger.bytes() < retained,
                "last alias releases payload charge"
            );
        }
    }

    #[test]
    fn key_scratch_refusal_precedes_its_allocations_and_releases_on_error() {
        let axioms = fixture();
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.classify(&refs, None, &Limits::default()).unwrap();
        let ix = sat.index.as_ref().unwrap();
        let view = Global(&sat.ctx);
        let held = AtomicIsize::new(0);
        let refused = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            delta <= 0
        };
        let (r, stats) = measure(|| key_merges(ix, &view, &refused));
        assert!(matches!(r, Err(Halt::Stopped)));
        assert_eq!(stats.events, 0);
        assert_eq!(held.load(Ordering::Relaxed), 0);
        // A sufficient grant must do the real key work and release its scratch. When all
        // equalities are already saturated the returned merge list is empty and holds
        // nothing.
        let grants = AtomicUsize::new(0);
        let admitted = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            if delta > 0 {
                grants.fetch_add(1, Ordering::Relaxed);
            }
            true
        };
        let merges = key_merges(ix, &view, &admitted).unwrap();
        assert!(grants.load(Ordering::Relaxed) > 0);
        assert!(merges.is_empty());
        assert_eq!(held.load(Ordering::Relaxed), 0);
        drop(merges);
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn conditional_clone_refusal_precedes_state_copy_allocation() {
        let axioms = fixture();
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.classify(&refs, None, &Limits::default()).unwrap();
        let root = sat
            .interner
            .class(&crate::model::Class::new("urn:numeric-world:C0"));
        let ix = sat.index.as_ref().unwrap();
        let held = AtomicIsize::new(0);
        let bound = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            delta <= 0
        };
        let mut world = World::new(ix, &sat.ctx, None, &[], &[], &bound);
        // Prepare the legacy delivery buffers outside the measured region, so the
        // zero-allocation assertion addresses the newly guarded state-copy operation.
        world.slots.insert(
            root,
            Slot {
                real: true,
                todo: vec![Concl::Sub(BOTTOM)],
                queued: true,
                ..Slot::default()
            },
        );
        world.queue.push(root);
        world.waiting = 1;
        let (_, stats) = measure(|| world.drain());
        assert!(world.halted);
        assert!(world.slots[&root].st.is_none());
        assert_eq!(stats.events, 0);
        drop(world);
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }
    #[test]
    fn key_halts_propagate_from_both_real_callers_and_reuse_is_safe() {
        let axioms = fixture();
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let expected = sat
            .classify(
                &refs,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
        let cancelled = Arc::new(|| KEY_ADMITTING.with(Cell::get));
        assert_eq!(
            sat.classify(
                &refs,
                None,
                &Limits {
                    threads: 1,
                    cancelled: Some(cancelled),
                    ..Limits::default()
                }
            )
            .unwrap_err(),
            crate::classify::Error::Cancelled
        );
        let reused = sat
            .classify(
                &refs,
                None,
                &Limits {
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
        assert_eq!(reused.taxonomy, expected.taxonomy);
        assert_eq!(reused.consistent, expected.consistent);
        assert!(sat.excluded().is_empty());
        let root = sat
            .interner
            .class(&crate::model::Class::new("urn:numeric-world:C0"));
        let held = AtomicIsize::new(0);
        let bound = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            !KEY_ADMITTING.with(Cell::get)
        };
        let world = World::new(
            sat.index.as_ref().unwrap(),
            &sat.ctx,
            None,
            &[],
            &[],
            &bound,
        );
        assert!(
            matches!(world.classify(root), Err(Halt::Stopped)),
            "world caller must propagate key scratch refusal"
        );
        assert_eq!(held.load(Ordering::Relaxed), 0);
        let allowed = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            true
        };
        let world = World::new(
            sat.index.as_ref().unwrap(),
            &sat.ctx,
            None,
            &[],
            &[],
            &allowed,
        );
        assert!(world.classify(root).is_ok());
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }

    /// Astra r12 minor implementation note test: `ActivationFlushGuard::drop` transfers
    /// `data_growth` to `World::{held, reported}` BEFORE calling `(self.bound)(-charged)`
    /// to refund buffered messages. With both counters nonzero and a cancellation panic
    /// armed ONLY for that negative message-refund call, catching the original panic and
    /// dropping the world must return `WorldBudget.held` to its exact starting balance.
    #[test]
    fn activation_flush_guard_drop_transfers_data_growth_before_message_refund_panic() {
        use super::super::saturate::Totals;
        use super::super::{Limits, Saturation, WorldBudget};
        use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
        use std::sync::atomic::AtomicBool;

        #[derive(Debug, PartialEq, Eq)]
        struct RefundPanic;

        let ax = owner_axioms("SubClassOf(:A :B)");
        let kinds: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.saturate(&kinds, None, &Limits::default()).unwrap();

        let arm_panic = Arc::new(AtomicBool::new(false));
        let arm_clone = arm_panic.clone();
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                if arm_clone.load(Ordering::SeqCst) {
                    panic_any(RefundPanic);
                }
                false
            })),
            ..Limits::default()
        };
        let mut totals = Totals {
            peak: 4096,
            paid: 4096,
            ..Totals::default()
        };
        let budget = WorldBudget::start(&limits, None, 4096, &mut totals).unwrap();
        // Establish a known non-zero starting balance (64 B held outside this world).
        assert!(budget.tell(64));
        assert_eq!(budget.held.load(Ordering::Relaxed), 64);

        let bound = |delta: isize| budget.tell(delta);
        let world = World::new(
            sat.index.as_ref().unwrap(),
            &sat.ctx,
            None,
            &[],
            &[],
            &bound,
        );
        let data_growth = Cell::new(0isize);
        let charged = Cell::new(0isize);
        // Simulate an activation that admitted 96 B of local data growth AND 48 B of
        // buffered outgoing messages, both live in `WorldBudget.held`.
        assert!(bound(96));
        data_growth.set(96);
        assert!(bound(48));
        charged.set(48);
        assert_eq!(budget.held.load(Ordering::Relaxed), 64 + 96 + 48);

        // Arm the cancellation panic ONLY for the negative message refund on ordinary
        // activation exit (NOT while already panicking!).
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let _guard = ActivationFlushGuard {
                held: &world.held,
                reported: &world.debit.reported,
                bound: &bound,
                data_growth: &data_growth,
                charged: &charged,
            };
            arm_panic.store(true, Ordering::SeqCst);
            // Normal scope exit drops `_guard`, which MUST transfer `data_growth` (96)
            // into `world.{held, debit.reported}` BEFORE calling `(bound)(-48)` which panics
            // in `WorldBudget::tell`'s cancellation poll (after already subtracting 48
            // from `budget.held`!).
        }))
        .unwrap_err();
        assert_eq!(
            caught.downcast_ref::<RefundPanic>(),
            Some(&RefundPanic),
            "original refund panic must reach catcher"
        );
        // Disarm so drop check verifies clean release (and even armed, unwind skips poll).
        arm_panic.store(false, Ordering::SeqCst);
        // `data_growth` (96) must already be in `world.{held, debit.reported}`, while `-48`
        // already retired from `budget.held` before the panic!
        assert_eq!(world.held.get(), 96);
        assert_eq!(world.debit.reported.get(), 96);
        assert_eq!(budget.held.load(Ordering::Relaxed), 64 + 96);

        drop(world);
        assert_eq!(
            budget.held.load(Ordering::Relaxed),
            64,
            "dropping world must release the 96 B local debit and return to exact starting balance"
        );
        // Cancellation-poll panics occur outside `admit_pooled` admission and leave `halt` unset,
        // matching `shared_world_found_row_tests::poll_panic_after_second_row_payment`.
        assert_eq!(budget.stopped(), Ok(()));
    }

    /// Design v12 §4.3.4 / r10 #3 / r11: exercises `WorldSink::conjunction` against the
    /// production `WorldBudget` across (a) global hit (0 B), (b) local segment-boundary
    /// refusal restoring `WorldBudget.held` immediately, (c) exact sufficient budget with
    /// zero double-count at `World::checkpoint`, and (d) panicking `charge` and panicking
    /// `cancelled` after an earlier successful local insertion in the same activation.
    #[test]
    fn world_local_conjunction_accounting_and_unwind_with_production_budget() {
        use super::super::saturate::Dynamic;
        use super::super::saturate::Totals;
        use super::super::{Error, Limits, Saturation, WorldBudget};
        use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
        use std::sync::atomic::AtomicUsize;

        let ax = owner_axioms("SubClassOf(:A :B)");
        let kinds: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.saturate(&kinds, None, &Limits::default()).unwrap();

        // (a) Global hit requests 0 bytes even under a refusing bound.
        let global_dyn = Dynamic::new(100);
        let global_ex = global_dyn.intern(&[1, 2]);
        {
            let limits = Limits {
                charge: Some(Arc::new(|_| false)),
                ..Limits::default()
            };
            let charge = limits
                .charge
                .as_deref()
                .map(|f| f as &(dyn Fn(usize) -> bool + Sync));
            let mut totals = Totals {
                peak: 4096,
                paid: 4096,
                ..Totals::default()
            };
            let budget = WorldBudget::start(&limits, charge, 4096, &mut totals).unwrap();
            let calls = AtomicUsize::new(0);
            let bound = |d: isize| {
                calls.fetch_add(1, Ordering::Relaxed);
                budget.tell(d)
            };
            let world = World::new(
                sat.index.as_ref().unwrap(),
                &sat.ctx,
                Some(&global_dyn),
                &[],
                &[],
                &bound,
            );
            let growth = Cell::new(0);
            let halted = Cell::new(false);
            let overflow = Cell::new(false);
            let mut sink = WorldSink {
                me: 0,
                local: &mut Vec::new(),
                out: &mut Vec::new(),
                reporter: Reporter::Callback(&bound),
                data_growth: &growth,
                halted: &halted,
                overflow: &overflow,
                ctx_len: sat.ctx.len(),
                dynamic: Some(&global_dyn),
                table: world.local.clone(),
                grown: &Cell::new(0),
                charged: &Cell::new(0),
            };
            assert_eq!(sink.conjunction(&[1, 2]), Some(global_ex));
            assert_eq!(calls.load(Ordering::Relaxed), 0, "global hit requests 0 B");
            assert_eq!(growth.get(), 0);
            assert!(!halted.get());
        }

        // (b) Local segment-boundary miss with refusing budget: zero segment allocation,
        // zero published ID, restores `WorldBudget.held` immediately back to 64, records
        // refusal stop & attempted peak, and dropping world releases earlier 64 -> 0.
        {
            let limits = Limits {
                charge: Some(Arc::new(|_| false)),
                ..Limits::default()
            };
            let charge = limits
                .charge
                .as_deref()
                .map(|f| f as &(dyn Fn(usize) -> bool + Sync));
            let mut totals = Totals {
                peak: 4160,
                paid: 4160,
                ..Totals::default()
            };
            let budget = WorldBudget::start(&limits, charge, 4096, &mut totals).unwrap();
            let bound = |d: isize| budget.tell(d);
            let world = World::new(
                sat.index.as_ref().unwrap(),
                &sat.ctx,
                None,
                &[],
                &[],
                &bound,
            );
            assert!(bound(64));
            world.held.set(64);
            world.debit.reported.set(64);
            assert_eq!(budget.held.load(Ordering::Relaxed), 64);

            let growth = Cell::new(0);
            let halted = Cell::new(false);
            let overflow = Cell::new(false);
            let mut sink = WorldSink {
                me: 0,
                local: &mut Vec::new(),
                out: &mut Vec::new(),
                reporter: Reporter::Callback(&bound),
                data_growth: &growth,
                halted: &halted,
                overflow: &overflow,
                ctx_len: sat.ctx.len(),
                dynamic: None,
                table: world.local.clone(),
                grown: &Cell::new(0),
                charged: &Cell::new(0),
            };
            assert_eq!(sink.conjunction(&[10, 20]), None);
            assert!(halted.get());
            assert_eq!(world.local.len(), 0, "refused miss must publish zero ID");
            assert_eq!(
                world.local.bytes(),
                0,
                "refused miss must allocate zero segment"
            );
            assert_eq!(growth.get(), 0);
            assert_eq!(
                budget.held.load(Ordering::Relaxed),
                64,
                "refused local miss must restore WorldBudget.held back to 64 immediately"
            );
            assert!(matches!(budget.stopped(), Err(Error::Memory { used, .. }) if used > 4160));
            drop(world);
            assert_eq!(budget.held.load(Ordering::Relaxed), 0);
        }

        // (c) Local segment-boundary miss with exact sufficient budget: zero double-count
        // delta at next `World::checkpoint` and exact release on `World::drop`.
        {
            let limits = Limits::default();
            let mut totals = Totals {
                peak: 4096,
                paid: 4096,
                ..Totals::default()
            };
            let budget = WorldBudget::start(&limits, None, 4096, &mut totals).unwrap();
            let bound = |d: isize| budget.tell(d);
            let mut world = World::new(
                sat.index.as_ref().unwrap(),
                &sat.ctx,
                None,
                &[],
                &[],
                &bound,
            );
            let growth = Cell::new(0);
            let halted = Cell::new(false);
            let overflow = Cell::new(false);
            let charged = Cell::new(0);
            let id = {
                let _flush = ActivationFlushGuard {
                    held: &world.held,
                    reported: &world.debit.reported,
                    bound: &bound,
                    data_growth: &growth,
                    charged: &charged,
                };
                let mut sink = WorldSink {
                    me: 0,
                    local: &mut Vec::new(),
                    out: &mut Vec::new(),
                    reporter: Reporter::Callback(&bound),
                    data_growth: &growth,
                    halted: &halted,
                    overflow: &overflow,
                    ctx_len: sat.ctx.len(),
                    dynamic: None,
                    table: world.local.clone(),
                    grown: &Cell::new(0),
                    charged: &charged,
                };
                sink.conjunction(&[10, 20]).expect("sufficient budget")
            };
            assert!(id >= sat.ctx.len() as u32);
            let exact_bytes = world.local.bytes();
            assert!(exact_bytes > 0);
            assert_eq!(world.local.unadmitted_bytes(), 0);
            assert_eq!(budget.held.load(Ordering::Relaxed), exact_bytes as isize);
            world.checkpoint(0);
            assert!(!world.halted);
            assert_eq!(
                budget.held.load(Ordering::Relaxed),
                exact_bytes as isize,
                "checkpoint must not double-count admitted local conjunction bytes"
            );
            drop(world);
            assert_eq!(budget.held.load(Ordering::Relaxed), 0);
        }

        // (d) Panicking `charge` OR panicking `cancelled` after an earlier successful
        // local insertion in the same activation: catches original panic, rolls back
        // in-flight delta, transfers earlier retained insertion via `ActivationFlushGuard`,
        // releases cleanly on `World::drop` (`held == 0`), and preserves `paid`.
        #[derive(Debug, PartialEq, Eq)]
        struct CallbackBoom;
        for panic_in_charge in [true, false] {
            let arm = Arc::new(AtomicUsize::new(0));
            let arm_c = arm.clone();
            let arm_x = arm.clone();
            let limits = Limits {
                charge: Some(Arc::new(move |_| {
                    if panic_in_charge && arm_c.load(Ordering::SeqCst) == 1 {
                        panic_any(CallbackBoom);
                    }
                    true
                })),
                cancelled: Some(Arc::new(move || {
                    if !panic_in_charge && arm_x.load(Ordering::SeqCst) == 1 {
                        panic_any(CallbackBoom);
                    }
                    false
                })),
                ..Limits::default()
            };
            let charge = limits
                .charge
                .as_deref()
                .map(|f| f as &(dyn Fn(usize) -> bool + Sync));
            let mut totals = Totals {
                peak: 4096,
                paid: 4096,
                ..Totals::default()
            };
            let budget = WorldBudget::start(&limits, charge, 4096, &mut totals).unwrap();
            let bound = |d: isize| budget.tell(d);
            let world = World::new(
                sat.index.as_ref().unwrap(),
                &sat.ctx,
                None,
                &[],
                &[],
                &bound,
            );
            let growth = Cell::new(0);
            let halted = Cell::new(false);
            let overflow = Cell::new(false);
            let charged = Cell::new(0);

            let first_bytes = Cell::new(0usize);
            let caught = catch_unwind(AssertUnwindSafe(|| {
                let _flush = ActivationFlushGuard {
                    held: &world.held,
                    reported: &world.debit.reported,
                    bound: &bound,
                    data_growth: &growth,
                    charged: &charged,
                };
                let mut sink = WorldSink {
                    me: 0,
                    local: &mut Vec::new(),
                    out: &mut Vec::new(),
                    reporter: Reporter::Callback(&bound),
                    data_growth: &growth,
                    halted: &halted,
                    overflow: &overflow,
                    ctx_len: sat.ctx.len(),
                    dynamic: None,
                    table: world.local.clone(),
                    grown: &Cell::new(0),
                    charged: &charged,
                };
                // First local insertion succeeds (allocates segment 0 + entry).
                assert!(sink.conjunction(&[1, 2]).is_some());
                first_bytes.set(world.local.bytes());
                // Now arm the callback panic and request a distinct second insertion.
                arm.store(1, Ordering::SeqCst);
                let _ = sink.conjunction(&[3, 4]);
            }))
            .unwrap_err();
            assert_eq!(
                caught.downcast_ref::<CallbackBoom>(),
                Some(&CallbackBoom),
                "panic_in_charge={panic_in_charge}: original panic must reach catcher"
            );
            budget.finish(&mut totals);
            assert!(
                totals.paid >= 4096 + first_bytes.get(),
                "prior successful pool payment must be preserved in paid ({})",
                totals.paid
            );
            assert_eq!(
                budget.held.load(Ordering::Relaxed),
                first_bytes.get() as isize,
                "in-flight delta must roll back while earlier insertion stays tracked on world"
            );
            assert_eq!(
                budget.stopped(),
                if panic_in_charge {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                },
                "charge panics inside admit_pooled publish Cancelled; cancellation-poll panics outside admission leave halt unset"
            );
            // Disarm before the non-unwinding post-catch drop; during unwind above,
            // `WorldDeltaGuard` and `ActivationFlushGuard` already ran with `arm == 1`.
            arm.store(0, Ordering::SeqCst);
            drop(world);
            assert_eq!(
                budget.held.load(Ordering::Relaxed),
                0,
                "dropping world must release the earlier retained insertion completely"
            );
        }

        // Speculative vs retained overflow both halt and mark overflow on WorldSink.
        {
            let bound = |_: isize| true;
            let world = World::new(
                sat.index.as_ref().unwrap(),
                &sat.ctx,
                None,
                &[],
                &[],
                &bound,
            );
            for retained in [false, true] {
                let halted = Cell::new(false);
                let overflow = Cell::new(false);
                let mut sink = WorldSink {
                    me: 0,
                    local: &mut Vec::new(),
                    out: &mut Vec::new(),
                    reporter: Reporter::Callback(&bound),
                    data_growth: &Cell::new(0),
                    halted: &halted,
                    overflow: &overflow,
                    ctx_len: sat.ctx.len(),
                    dynamic: None,
                    table: world.local.clone(),
                    grown: &Cell::new(0),
                    charged: &Cell::new(0),
                };
                if retained {
                    sink.retained_overflow();
                } else {
                    sink.speculative_overflow();
                }
                assert!(halted.get());
                assert!(overflow.get());
            }
        }
    }

    /// Like `before_keys`, but allows arbitrary key-class membership size (not fixed to 2).
    fn before_keys_many(body: &str) -> Saturation {
        let original = owner_axioms(body);
        let empty = crate::model::Class::new("urn:key-owner:empty");
        let empty_axiom = crate::model::AxiomKind::SubClassOf(
            empty.clone().into(),
            crate::model::Class::nothing().into(),
        );
        let mut shadow = original.clone();
        for a in &mut shadow {
            if let crate::model::AxiomKind::HasKey(class, _, _) = &mut a.kind {
                *class = empty.clone().into();
            }
        }
        shadow.push(empty_axiom.clone().into());
        let refs = shadow.iter().map(|a| &a.kind).collect::<Vec<_>>();
        let mut sat = Saturation::new();
        let result = sat.classify(&refs, None, &Limits::default()).unwrap();
        assert!(result.complete && result.consistent && sat.excluded().is_empty());
        let mut normalized = crate::classify::index::Axioms::default();
        for ax in original
            .iter()
            .map(|a| &a.kind)
            .chain(std::iter::once(&empty_axiom))
        {
            assert!(
                crate::classify::index::normalize(ax, &mut sat.interner, &mut normalized).is_none()
            );
        }
        sat.index.as_mut().unwrap().keys = normalized.keys;
        sat
    }

    #[test]
    fn key_posting_sparse_data_and_object_avoids_quadratic_pair_checks() {
        let limits = Limits {
            threads: 1,
            ..Limits::default()
        };
        // 2,000 individuals with unique data keys: posting produces 0 candidate pair checks
        // instead of 2,000 * 1,999 / 2 = 1,999,000.
        let n = 2_000usize;
        let mut unique_body = String::from("HasKey(:K () (:d)) ");
        for i in 0..n {
            unique_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{i}\"^^xsd:integer) "
            ));
        }
        let sat = before_keys_many(&unique_body);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert!(merges.is_empty());
        assert_eq!(stats.posting_used, 2, "Pass 1 and Pass 2 both use posting");
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(
            stats.pair_checks, 0,
            "unique sparse keys must check 0 pairs, not O(N^2)"
        );
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // 2,000 individuals in 500 buckets of 2 + 1,000 unique (data property):
        // O(N) pair checks (500 per pass = 1,000 total) instead of ~4,000,000.
        let mut bucket_body = String::from("HasKey(:K () (:d)) ");
        for i in 0..1_000 {
            let bucket = i / 2;
            bucket_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{bucket}\"^^xsd:integer) "
            ));
        }
        for i in 1_000..n {
            bucket_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{i}\"^^xsd:integer) "
            ));
        }
        let sat = before_keys_many(&bucket_body);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), 500);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(stats.pair_checks, 1_000);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // 2,000 individuals with sparse object-property keys (400 pairs + 1,200 unique):
        let mut obj_body = String::from("HasKey(:K (:r) ()) ");
        for i in 0..800 {
            let target = i / 2;
            obj_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) ObjectPropertyAssertion(:r :i{i} :t{target}) "
            ));
        }
        for i in 800..n {
            obj_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) ObjectPropertyAssertion(:r :i{i} :t{i}) "
            ));
        }
        let sat = before_keys_many(&obj_body);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), 400);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(stats.pair_checks, 800);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn key_posting_multi_property_skips_dense_property_and_deduplicates_multi_valued() {
        let limits = Limits {
            threads: 1,
            ..Limits::default()
        };
        // Property `:d1` is completely dense (160 individuals share "common"), while `:d2`
        // is selective (unique except for 3 pairs). Probing must skip `:d1` and index `:d2`.
        let n = DENSE_BUCKET_THRESHOLD + 32;
        let mut body = String::from("HasKey(:K () (:d1 :d2)) ");
        for i in 0..n {
            let d2 = if i < 6 { i / 2 } else { i };
            body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d1 :i{i} \"common\"^^xsd:string) DataPropertyAssertion(:d2 :i{i} \"{d2}\"^^xsd:integer) "
            ));
        }
        let sat = before_keys_many(&body);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), 3);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(stats.pair_checks, 6, "3 pairs across Pass 1 and Pass 2");
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // Multi-valued posting property: `:i0` and `:i1` share 3 distinct values on `:d`,
        // among 36 members. `has_earlier_shared_value` must verify and emit `(:i0, :i1)`
        // exactly once per pass, not 3 times.
        let mut mv_body = String::from("HasKey(:K () (:d)) ");
        for i in 0..36 {
            mv_body.push_str(&format!("ClassAssertion(:K :i{i}) "));
            if i < 2 {
                for v in 0..3 {
                    mv_body.push_str(&format!(
                        "DataPropertyAssertion(:d :i{i} \"shared-{v}\"^^xsd:string) "
                    ));
                }
            } else {
                mv_body.push_str(&format!(
                    "DataPropertyAssertion(:d :i{i} \"uniq-{i}\"^^xsd:string) "
                ));
            }
        }
        let sat = before_keys_many(&mv_body);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), 1);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(
            stats.pair_checks, 2,
            "pair sharing 3 values must be verified once per pass"
        );
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn key_posting_object_and_data_combined_with_subproperties_and_deps() {
        // Combined object + data HasKey with subproperties and canonical numeric values,
        // tested through `key_merges_with_deps`.
        let mut body = String::from(
            "SubObjectPropertyOf(:rSub :r) SubDataPropertyOf(:dSub :d) HasKey(:K (:r) (:d)) ",
        );
        // Pair (:i0, :i1) matches on both :r (via :rSub) and :d (via 7 == 7.0 and :dSub).
        body.push_str(
            "ClassAssertion(:K :i0) ClassAssertion(:K :i1) \
             ObjectPropertyAssertion(:rSub :i0 :t01) ObjectPropertyAssertion(:r :i1 :t01) \
             DataPropertyAssertion(:dSub :i0 \"7\"^^xsd:integer) DataPropertyAssertion(:d :i1 \"7.0\"^^xsd:decimal) ",
        );
        // (:i2, :i3) share :r only (different :d) -> must NOT merge.
        body.push_str(
            "ClassAssertion(:K :i2) ClassAssertion(:K :i3) \
             ObjectPropertyAssertion(:r :i2 :t23) ObjectPropertyAssertion(:r :i3 :t23) \
             DataPropertyAssertion(:d :i2 \"10\"^^xsd:integer) DataPropertyAssertion(:d :i3 \"11\"^^xsd:integer) ",
        );
        // (:i4, :i5) share :d only (different :r) -> must NOT merge.
        body.push_str(
            "ClassAssertion(:K :i4) ClassAssertion(:K :i5) \
             ObjectPropertyAssertion(:r :i4 :t4) ObjectPropertyAssertion(:r :i5 :t5) \
             DataPropertyAssertion(:d :i4 \"20\"^^xsd:integer) DataPropertyAssertion(:d :i5 \"20\"^^xsd:integer) ",
        );
        // Additional distinct individuals so posting index is active (>= POSTING_MIN_MEMBERS).
        for i in 6..36 {
            body.push_str(&format!(
                "ClassAssertion(:K :i{i}) ObjectPropertyAssertion(:r :i{i} :t{i}) DataPropertyAssertion(:d :i{i} \"{i}\"^^xsd:integer) "
            ));
        }
        let mut sat = before_keys_many(&body);
        let i0 = sat
            .interner
            .nominal(&crate::model::NamedIndividual::new("urn:key-owner:i0"));
        let i1 = sat
            .interner
            .nominal(&crate::model::NamedIndividual::new("urn:key-owner:i1"));
        let ix = sat.index.as_ref().unwrap();
        let limits = Limits::default();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let bound = |delta: isize| budget.tell(delta);
        let ((merges, opt_deps), stats) = key_match_test_hooks::with_stats(|| {
            key_merges_with_deps(ix, &Global(&sat.ctx), &bound, &budget).unwrap()
        });
        assert_eq!(merges.len(), 1);
        assert!(merges[0] == (i0, i1) || merges[0] == (i1, i0));
        let (deps, _) = opt_deps.expect("optional deps must be tracked");
        assert_eq!(deps.len(), 1);
        assert!(deps[0].real_deps.contains(&i0) && deps[0].real_deps.contains(&i1));
        assert!(!deps[0].ctx_deps.is_empty());
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        drop(merges);
        drop(deps);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn key_posting_dense_bucket_and_tight_budget_fallback() {
        // Part A: Single key value shared by > DENSE_BUCKET_THRESHOLD individuals on a
        // 1-column key now spans the bucket directly via posting (`b - 1` edges, 0 dense
        // fallback) instead of emitting O(b^2) pairs.
        let n_dense = DENSE_BUCKET_THRESHOLD + 12;
        let mut dense_body = String::from("HasKey(:K () (:d)) ");
        for i in 0..n_dense {
            dense_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"same\"^^xsd:string) "
            ));
        }
        let sat = before_keys_many(&dense_body);
        let ix = sat.index.as_ref().unwrap();
        let limits = Limits {
            threads: 1,
            ..Limits::default()
        };
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), n_dense - 1);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(stats.pair_checks, (n_dense - 1) * 2);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // Part B: Tight WorldBudget refuses optional posting allocation and falls back
        // cleanly to the dense loop without failing or leaking memory.
        let n_tight = 36usize;
        let pad = "p".repeat(256);
        let mut tight_body = String::from("HasKey(:K () (:d)) ");
        for i in 0..n_tight {
            let v = if i < 2 {
                format!("{pad}-pair")
            } else {
                format!("{pad}-{i:03}")
            };
            tight_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{v}\"^^xsd:string) "
            ));
        }
        let sat = before_keys_many(&tight_body);
        let ix = sat.index.as_ref().unwrap();
        let unrestricted = Limits {
            threads: 1,
            ..Limits::default()
        };
        let mut cal_totals = Totals::default();
        let cal_budget = WorldBudget::start(&unrestricted, None, 0, &mut cal_totals).unwrap();
        let (cal_merges, cal_stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&cal_budget)).unwrap()
        });
        assert_eq!(cal_merges.len(), 1);
        assert_eq!(cal_stats.posting_used, 2);
        assert_eq!(cal_stats.budget_fallback, 0);
        drop(cal_merges);
        cal_budget.finish(&mut cal_totals);
        assert_eq!(cal_budget.held.load(Ordering::Relaxed), 0);

        // Cap below `cal_totals.peak` by half the posting size: mandatory KeyStorage
        // fits, optional posting is refused, and dense fallback completes cleanly.
        let tight_cap = cal_totals
            .peak
            .saturating_sub(n_tight * std::mem::size_of::<u32>() / 2);
        let tight_limits = Limits {
            threads: 1,
            max_memory: Some(tight_cap),
            ..Limits::default()
        };
        let mut tight_totals = Totals::default();
        let tight_budget = WorldBudget::start(&tight_limits, None, 0, &mut tight_totals).unwrap();
        let (tight_merges, tight_stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&tight_budget))
                .unwrap()
        });
        assert_eq!(tight_merges.len(), 1);
        assert!(
            tight_stats.budget_fallback >= 1,
            "tight budget must trigger posting budget fallback: {tight_stats:?}"
        );
        assert!(
            tight_stats.dense_fallback >= 1,
            "budget fallback must run dense member-pair loop: {tight_stats:?}"
        );
        drop(tight_merges);
        tight_budget.finish(&mut tight_totals);
        assert_eq!(tight_budget.held.load(Ordering::Relaxed), 0);
        assert!(tight_totals.peak <= tight_cap);
    }

    #[test]
    fn key_posting_equality_propagation_across_keys() {
        // Key 1 merges :a and :b via shared data key :d1 (among 36 members of :K1).
        // That equality makes :r(:c, :a) and :r(:d, :b) share a target, triggering Key 2
        // to merge :c and :d (among 36 members of :K2), propagating :TagD to :c.
        let mut body = String::from(
            "HasKey(:K1 () (:d1)) HasKey(:K2 (:r) ()) \
             ClassAssertion(:K1 :a) ClassAssertion(:K1 :b) \
             DataPropertyAssertion(:d1 :a \"k1-shared\"^^xsd:string) \
             DataPropertyAssertion(:d1 :b \"k1-shared\"^^xsd:string) \
             ClassAssertion(:K2 :c) ClassAssertion(:K2 :d) \
             ObjectPropertyAssertion(:r :c :a) ObjectPropertyAssertion(:r :d :b) \
             ClassAssertion(:TagD :d) ",
        );
        for i in 0..34 {
            body.push_str(&format!(
                "ClassAssertion(:K1 :u{i}) DataPropertyAssertion(:d1 :u{i} \"u-{i}\"^^xsd:string) \
                 ClassAssertion(:K2 :v{i}) ObjectPropertyAssertion(:r :v{i} :u{i}) "
            ));
        }
        let (mut sat, stats) = key_match_test_hooks::with_stats(|| classified_keys(&body));
        assert!(stats.posting_used >= 2);
        assert_eq!(stats.dense_fallback, 0);
        let a = sat
            .interner
            .nominal(&crate::model::NamedIndividual::new("urn:key-owner:a"));
        let b = sat
            .interner
            .nominal(&crate::model::NamedIndividual::new("urn:key-owner:b"));
        let c = sat
            .interner
            .nominal(&crate::model::NamedIndividual::new("urn:key-owner:c"));
        let d = sat
            .interner
            .nominal(&crate::model::NamedIndividual::new("urn:key-owner:d"));
        let tag_d = sat
            .interner
            .class(&crate::model::Class::new("urn:key-owner:TagD"));
        let mut a_eq_b = false;
        let mut c_eq_d = false;
        let mut c_has_tag = false;
        Global(&sat.ctx).with(a, &mut |st, _| a_eq_b = st.subs.contains(&b));
        Global(&sat.ctx).with(c, &mut |st, _| {
            c_eq_d = st.subs.contains(&d);
            c_has_tag = st.subs.contains(&tag_d);
        });
        assert!(a_eq_b, ":a and :b must merge via Key 1");
        assert!(c_eq_d, ":c and :d must merge via Key 2 after propagation");
        assert!(c_has_tag, ":c must inherit :TagD from :d");
    }

    #[test]
    fn key_posting_support_retraction_invalidates_affected_equality_only() {
        // Build an ontology with 36 members of :K so posting is active in
        // `key_merges_with_deps`: pair (:a, :b) merges via (:r, :d) and pair (:c, :d_ind)
        // merges independently via (:r, :d). Retracting any single supporting axiom for
        // (:a, :b) (data assertion, object assertion, or class assertion) must invalidate
        // (:a, :b) cleanly while keeping (:c, :d_ind) merged.
        let mut base = String::from("HasKey(:K (:r) (:d)) ");
        for i in 0..32 {
            base.push_str(&format!(
                "ClassAssertion(:K :bg{i}) ObjectPropertyAssertion(:r :bg{i} :tbg{i}) DataPropertyAssertion(:d :bg{i} \"bg-{i}\"^^xsd:string) "
            ));
        }
        let pair_cd = "ClassAssertion(:K :c) ClassAssertion(:K :d_ind) \
                       ObjectPropertyAssertion(:r :c :tcd) ObjectPropertyAssertion(:r :d_ind :tcd) \
                       DataPropertyAssertion(:d :c \"cd\"^^xsd:string) DataPropertyAssertion(:d :d_ind \"cd\"^^xsd:string) \
                       ClassAssertion(:TagCD :d_ind) ";
        let a_cls = "ClassAssertion(:K :a) ";
        let a_obj = "ObjectPropertyAssertion(:r :a :tab) ";
        let a_data = "DataPropertyAssertion(:d :a \"ab\"^^xsd:string) ";
        let b_all = "ClassAssertion(:K :b) ObjectPropertyAssertion(:r :b :tab) \
                     DataPropertyAssertion(:d :b \"ab\"^^xsd:string) ClassAssertion(:TagAB :b) ";

        let full_body = format!("{base}{pair_cd}{a_cls}{a_obj}{a_data}{b_all}");
        let limits = Limits {
            threads: 1,
            el_only: true,
            ..Limits::default()
        };

        for (label, retracted_body) in [
            (
                "retract data support",
                format!("{base}{pair_cd}{a_cls}{a_obj}{b_all}"),
            ),
            (
                "retract object support",
                format!("{base}{pair_cd}{a_cls}{a_data}{b_all}"),
            ),
            (
                "retract class support",
                format!("{base}{pair_cd}{a_obj}{a_data}{b_all}"),
            ),
        ] {
            let full_axioms = owner_axioms(&full_body);
            let full_refs: Vec<_> = full_axioms.iter().map(|a| &a.kind).collect();
            let mut sat = Saturation::new();
            let (out1, stats1) = key_match_test_hooks::with_stats(|| {
                sat.classify(&full_refs, None, &limits).unwrap()
            });
            assert!(
                out1.complete && out1.consistent,
                "{label}: initial classify"
            );
            assert!(
                stats1.posting_used >= 2 && stats1.dense_fallback == 0,
                "{label}: initial classify must use posting: {stats1:?}"
            );
            assert!(
                sat.el_deps.key_merges.len() >= 2,
                "{label}: both key merges must be tracked in el_deps"
            );

            let a = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:a"));
            let b = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:b"));
            let c = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:c"));
            let d_ind = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:d_ind"));
            let tag_ab = sat
                .interner
                .class(&crate::model::Class::new("urn:key-owner:TagAB"));
            let tag_cd = sat
                .interner
                .class(&crate::model::Class::new("urn:key-owner:TagCD"));

            let mut ab_before = false;
            let mut cd_before = false;
            Global(&sat.ctx).with(a, &mut |st, _| {
                ab_before = st.subs.contains(&b) && st.subs.contains(&tag_ab);
            });
            Global(&sat.ctx).with(c, &mut |st, _| {
                cd_before = st.subs.contains(&d_ind) && st.subs.contains(&tag_cd);
            });
            assert!(
                ab_before && cd_before,
                "{label}: both pairs must merge initially"
            );

            // Incrementally reclassify with one supporting assertion retracted.
            let next_axioms = owner_axioms(&retracted_body);
            let next_refs: Vec<_> = next_axioms.iter().map(|a| &a.kind).collect();
            let out2 = sat.classify(&next_refs, None, &limits).unwrap();
            assert!(
                out2.complete && out2.consistent,
                "{label}: retracted classify"
            );

            let a = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:a"));
            let b = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:b"));
            let c = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:c"));
            let d_ind = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new("urn:key-owner:d_ind"));
            let tag_ab = sat
                .interner
                .class(&crate::model::Class::new("urn:key-owner:TagAB"));
            let tag_cd = sat
                .interner
                .class(&crate::model::Class::new("urn:key-owner:TagCD"));

            let mut ab_after = false;
            let mut a_tag_after = false;
            let mut cd_after = false;
            Global(&sat.ctx).with(a, &mut |st, _| {
                ab_after = st.subs.contains(&b);
                a_tag_after = st.subs.contains(&tag_ab);
            });
            Global(&sat.ctx).with(c, &mut |st, _| {
                cd_after = st.subs.contains(&d_ind) && st.subs.contains(&tag_cd);
            });
            assert!(
                !ab_after && !a_tag_after,
                "{label}: retracted support must invalidate (:a, :b) equality"
            );
            assert!(
                cd_after,
                "{label}: unaffected (:c, :d_ind) equality must remain intact"
            );
        }
    }

    #[test]
    fn key_posting_callback_path_never_uses_mandatory_admission() {
        // P1 #1 regression: `key_merges` (Reporter::Callback, budget = None) must never
        // charge optional posting scratch through mandatory `KeyStorage`; under an exact
        // mandatory-only cap it falls back cleanly to dense matching without halting.
        let n = 64usize;
        let mut body = String::from("HasKey(:K () (:d)) ");
        for i in 0..n {
            let v = if i < 2 { 0 } else { i };
            body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{v}\"^^xsd:integer) "
            ));
        }
        let sat = before_keys_many(&body);
        let ix = sat.index.as_ref().unwrap();
        let held = AtomicIsize::new(0);
        let peak = AtomicUsize::new(0);
        let measure_bound = |delta: isize| {
            let now = held.fetch_add(delta, Ordering::Relaxed) + delta;
            peak.fetch_max(now.max(0) as usize, Ordering::Relaxed);
            true
        };
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges(ix, &Global(&sat.ctx), &measure_bound).unwrap()
        });
        assert_eq!(merges.len(), 1);
        assert_eq!(
            stats.posting_used, 0,
            "callback path without WorldBudget must not allocate mandatory posting"
        );
        assert_eq!(stats.dense_fallback, 2);
        drop(merges);
        assert_eq!(held.load(Ordering::Relaxed), 0);

        // Exact mandatory peak must succeed on the callback path.
        let exact_cap = peak.load(Ordering::Relaxed);
        let capped = |delta: isize| {
            let now = held.fetch_add(delta, Ordering::Relaxed) + delta;
            delta <= 0 || (now.max(0) as usize) <= exact_cap
        };
        let merges = key_merges(ix, &Global(&sat.ctx), &capped).unwrap();
        assert_eq!(merges.len(), 1);
        drop(merges);
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn key_posting_parallel_headroom_gate_prevents_sibling_starvation() {
        // P1 #2 regression: under a parallel WorldBudget (`threads: 4`) with ANY finite
        // cap, optional postings must be refused so a concurrent sibling world can use
        // the full remaining mandatory budget without hitting `WORLD_MEMORY`.
        let n = 64usize;
        let mut body = String::from("HasKey(:K () (:d)) ");
        for i in 0..n {
            let v = if i < 2 { 0 } else { i };
            body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{v}\"^^xsd:integer) "
            ));
        }
        let sat = before_keys_many(&body);
        let ix = sat.index.as_ref().unwrap();
        // Measure mandatory-only peak via callback path.
        let held = AtomicIsize::new(0);
        let mandatory_peak = AtomicUsize::new(0);
        let measure_bound = |delta: isize| {
            let now = held.fetch_add(delta, Ordering::Relaxed) + delta;
            mandatory_peak.fetch_max(now.max(0) as usize, Ordering::Relaxed);
            true
        };
        drop(key_merges(ix, &Global(&sat.ctx), &measure_bound).unwrap());
        let sibling_mandatory = 1usize << 20; // 1 MiB sibling mandatory allocation
        let cap = mandatory_peak
            .load(Ordering::Relaxed)
            .saturating_add(sibling_mandatory);
        let limits = Limits {
            threads: 4,
            max_memory: Some(cap),
            ..Limits::default()
        };
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        // (1) Large headroom (> 16x posting size; 1 MiB = 4,096x the 256 B posting):
        //     must still refuse optional posting on a finite-cap parallel budget.
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), 1);
        assert_eq!(
            stats.posting_used, 0,
            "parallel finite-cap budget must refuse optional posting even with >16x headroom"
        );
        assert!(stats.budget_fallback >= 1);
        assert_eq!(stats.dense_fallback, 2);
        drop(merges);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // (2) Hold the full remaining sibling mandatory allocation concurrently across
        //     `key_merges_reported`: mandatory key storage + sibling allocation exactly
        //     reaches `cap`, and refusing optional posting ensures zero `WORLD_MEMORY` halt.
        assert!(budget.tell(sibling_mandatory as isize));
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        budget.retire(sibling_mandatory as isize);
        assert_eq!(merges.len(), 1);
        assert_eq!(
            stats.posting_used, 0,
            "parallel finite-cap budget must refuse optional posting so siblings never starve"
        );
        assert!(stats.budget_fallback >= 1);
        assert_eq!(stats.dense_fallback, 2);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);
        assert!(totals.peak <= cap);

        // (3) Charge-only parallel budget (`max_memory: None, charge: Some(...)`):
        //     must also refuse optional posting so siblings' mandatory pool draws are safe.
        let charge_limits = Limits {
            threads: 4,
            max_memory: None,
            charge: Some(Arc::new(|_| true)),
            ..Limits::default()
        };
        let charge_fn = charge_limits
            .charge
            .as_deref()
            .map(|f| f as &(dyn Fn(usize) -> bool + Sync));
        let mut charge_totals = Totals::default();
        let charge_budget =
            WorldBudget::start(&charge_limits, charge_fn, 0, &mut charge_totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&charge_budget))
                .unwrap()
        });
        assert_eq!(merges.len(), 1);
        assert_eq!(
            stats.posting_used, 0,
            "parallel charge-only budget must refuse optional posting"
        );
        assert!(stats.budget_fallback >= 1);
        assert_eq!(stats.dense_fallback, 2);
        drop(merges);
        charge_budget.finish(&mut charge_totals);
        assert_eq!(charge_budget.held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn key_posting_never_evicts_key_merge_dep_tracking() {
        // P2 #3 regression: when `posting` is admitted while `KeyMergeDep` records are
        // being built and a `KeyMergeDep` step hits `max_memory`, `key_merges_with_deps`
        // must drop the optional posting and retry dense BEFORE clearing `KeyMergeDep`
        // tracking, returning `Some(deps)` intact.
        let n = 64usize;
        let mut body = String::from("HasKey(:K () (:d)) ");
        for i in 0..n {
            // 16 distinct merging pairs (32 individuals) + 32 unique individuals.
            let v = if i < 32 { i / 2 } else { i };
            body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"{v}\"^^xsd:integer) "
            ));
        }
        let sat = before_keys_many(&body);
        let ix = sat.index.as_ref().unwrap();
        let unrestricted = Limits {
            threads: 1,
            ..Limits::default()
        };
        // Calibrate peak with posting active.
        let mut cal_totals = Totals::default();
        let cal_budget = WorldBudget::start(&unrestricted, None, 0, &mut cal_totals).unwrap();
        let cal_bound = |delta: isize| cal_budget.tell(delta);
        let ((cal_merges, cal_deps), cal_stats) = key_match_test_hooks::with_stats(|| {
            key_merges_with_deps(ix, &Global(&sat.ctx), &cal_bound, &cal_budget).unwrap()
        });
        assert_eq!(cal_merges.len(), 16);
        assert_eq!(cal_deps.as_ref().unwrap().0.len(), 16);
        assert_eq!(cal_stats.posting_used, 2);
        drop(cal_merges);
        drop(cal_deps);
        cal_budget.finish(&mut cal_totals);

        // Sweep caps just below `cal_totals.peak` down by `posting_bytes`: at least one
        // cap must admit posting initially, hit memory on `KeyMergeDep`, retry without
        // posting, and STILL return `Some(deps)` with all 16 `KeyMergeDep` records!
        let posting_bytes = n * std::mem::size_of::<u32>();
        let mut saw_preserved = false;
        let mut cap = cal_totals.peak.saturating_sub(16);
        let floor = cal_totals.peak.saturating_sub(posting_bytes * 2);
        while cap >= floor {
            let lim = Limits {
                threads: 1,
                max_memory: Some(cap),
                ..Limits::default()
            };
            let mut totals = Totals::default();
            let budget = WorldBudget::start(&lim, None, 0, &mut totals).unwrap();
            let bound = |delta: isize| budget.tell(delta);
            let ((merges, opt_deps), stats) = key_match_test_hooks::with_stats(|| {
                key_merges_with_deps(ix, &Global(&sat.ctx), &bound, &budget).unwrap()
            });
            assert_eq!(merges.len(), 16);
            if stats.dep_retry_without_posting >= 1 {
                let (deps, _) = opt_deps
                    .as_ref()
                    .expect("retrying without posting must preserve KeyMergeDep tracking");
                assert_eq!(deps.len(), 16);
                saw_preserved = true;
            }
            drop(merges);
            drop(opt_deps);
            budget.finish(&mut totals);
            assert_eq!(budget.held.load(Ordering::Relaxed), 0);
            assert!(totals.peak <= cap);
            if saw_preserved {
                break;
            }
            if cap < 32 {
                break;
            }
            cap -= 32;
        }
        assert!(
            saw_preserved,
            "expected a tight cap to trigger dep_retry_without_posting while preserving KeyMergeDep"
        );
    }

    #[test]
    fn key_posting_multi_valued_total_bucket_pair_cap_falls_back_to_dense() {
        // Part A: On a 1-column multivalued key, spanning forest directly spans bucket 0
        // in `shared_members - 1` edges and the per-key DSU skips buckets 1..3 in O(b),
        // needing no dense fallback.
        let n = 40usize;
        let shared_members = 20usize;
        let values = 4usize;
        let mut body = String::from("HasKey(:K () (:d)) ");
        for i in 0..n {
            body.push_str(&format!("ClassAssertion(:K :i{i}) "));
            if i < shared_members {
                for v in 0..values {
                    body.push_str(&format!(
                        "DataPropertyAssertion(:d :i{i} \"mv-{v}\"^^xsd:string) "
                    ));
                }
            } else {
                body.push_str(&format!(
                    "DataPropertyAssertion(:d :i{i} \"uniq-{i}\"^^xsd:string) "
                ));
            }
        }
        let sat = before_keys_many(&body);
        let ix = sat.index.as_ref().unwrap();
        let limits = Limits {
            threads: 1,
            ..Limits::default()
        };
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), shared_members - 1);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(stats.pair_checks, (shared_members - 1) * 2);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // Part B: On a multivalued 2-column key where every column trips the cross-bucket
        // total pair cap (`4 * 190 = 760 >= dense_pairs / 2 = 390`), posting still falls
        // back to the DSU-pruned dense loop and emits a spanning forest (`shared - 1` edges).
        let mut mv2_body = String::from("HasKey(:K () (:d1 :d2)) ");
        for i in 0..n {
            mv2_body.push_str(&format!("ClassAssertion(:K :i{i}) "));
            if i < shared_members {
                for v in 0..values {
                    mv2_body.push_str(&format!(
                        "DataPropertyAssertion(:d1 :i{i} \"mv1-{v}\"^^xsd:string) \
                         DataPropertyAssertion(:d2 :i{i} \"mv2-{v}\"^^xsd:string) "
                    ));
                }
            } else {
                mv2_body.push_str(&format!(
                    "DataPropertyAssertion(:d1 :i{i} \"uniq1-{i}\"^^xsd:string) \
                     DataPropertyAssertion(:d2 :i{i} \"uniq2-{i}\"^^xsd:string) "
                ));
            }
        }
        let sat = before_keys_many(&mv2_body);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), shared_members - 1);
        assert_eq!(
            stats.posting_used, 0,
            "cross-bucket total pair cap must reject multi-column multivalued blowup"
        );
        assert_eq!(stats.dense_fallback, 2);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn key_posting_sort_cancellation_stops_cleanly_for_object_and_data() {
        // Direct check of `fallible_heapsort_by`: sorts correctly when uncancelled and
        // halts mid-sort with `Halt::Stopped` on cancellation without panicking.
        let mut xs: Vec<u32> = (0..5_000u32).rev().collect();
        fallible_heapsort_by(&mut xs, |a, b| a.cmp(b), &|_| true).unwrap();
        assert!(xs.windows(2).all(|w| w[0] <= w[1]));

        let mut ys: Vec<u32> = (0..5_000u32).rev().collect();
        let polls = AtomicUsize::new(0);
        let stop_after_one = |_: isize| polls.fetch_add(1, Ordering::Relaxed) < 1;
        assert!(matches!(
            fallible_heapsort_by(&mut ys, |a, b| a.cmp(b), &stop_after_one),
            Err(Halt::Stopped)
        ));
        assert!(polls.load(Ordering::Relaxed) >= 1);

        // End-to-end cancellation during `sort_posting_by` (> POSTING_POLL_STRIDE rows)
        // for both object-property and data-property postings.
        let members = 40usize;
        let vals_per_member = 110usize; // 4,400 posting rows > 4,096
        let mut obj_body = String::from("HasKey(:K (:r) ()) ");
        let mut data_body = String::from("HasKey(:K () (:d)) ");
        for i in 0..members {
            obj_body.push_str(&format!("ClassAssertion(:K :i{i}) "));
            data_body.push_str(&format!("ClassAssertion(:K :i{i}) "));
            for v in 0..vals_per_member {
                let id = i * vals_per_member + v;
                obj_body.push_str(&format!("ObjectPropertyAssertion(:r :i{i} :t{id}) "));
                data_body.push_str(&format!(
                    "DataPropertyAssertion(:d :i{i} \"{id}\"^^xsd:integer) "
                ));
            }
        }
        for (label, body) in [("object posting", obj_body), ("data posting", data_body)] {
            let sat = before_keys_many(&body);
            let ix = sat.index.as_ref().unwrap();
            let count_polls = Arc::new(AtomicUsize::new(0));
            let cp = count_polls.clone();
            let probe_limits = Limits {
                threads: 1,
                cancelled: Some(Arc::new(move || {
                    cp.fetch_add(1, Ordering::Relaxed);
                    false
                })),
                ..Limits::default()
            };
            let mut totals = Totals::default();
            let budget = WorldBudget::start(&probe_limits, None, 0, &mut totals).unwrap();
            let (merges, stats) = key_match_test_hooks::with_stats(|| {
                key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
            });
            assert!(merges.is_empty(), "{label}: unique values merge nothing");
            assert_eq!(stats.posting_used, 2, "{label}: posting must be used");
            drop(merges);
            budget.finish(&mut totals);
            assert_eq!(budget.held.load(Ordering::Relaxed), 0);

            // Cancel mid-way through Pass 1 (inside `fallible_heapsort_by` / posting loop).
            let half_polls = (count_polls.load(Ordering::Relaxed) / 2).max(1);
            let seen = Arc::new(AtomicUsize::new(0));
            let sc = seen.clone();
            let cancel_limits = Limits {
                threads: 1,
                cancelled: Some(Arc::new(move || {
                    sc.fetch_add(1, Ordering::Relaxed) >= half_polls
                })),
                ..Limits::default()
            };
            let mut c_totals = Totals::default();
            let c_budget = WorldBudget::start(&cancel_limits, None, 0, &mut c_totals).unwrap();
            let res = key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&c_budget));
            assert!(
                matches!(res, Err(Halt::Stopped)),
                "{label}: mid-sort cancellation must halt cleanly"
            );
            c_budget.finish(&mut c_totals);
            assert_eq!(c_budget.held.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn key_spanning_forest_large_one_column_buckets_linear() {
        let limits = Limits {
            threads: 1,
            ..Limits::default()
        };

        // 1-column data key buckets of 2,500 and 10,000 members: must emit `b - 1`
        // spanning forest edges in linear memory and time instead of `b * (b - 1) / 2`.
        for b in [2_500usize, 10_000usize] {
            let mut body = String::from("HasKey(:K () (:d)) ");
            for i in 0..b {
                body.push_str(&format!(
                    "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"shared\"^^xsd:string) "
                ));
            }
            let sat = before_keys_many(&body);
            let ix = sat.index.as_ref().unwrap();
            let mut totals = Totals::default();
            let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
            let start = std::time::Instant::now();
            let (merges, stats) = key_match_test_hooks::with_stats(|| {
                key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
            });
            let elapsed = start.elapsed();
            assert_eq!(
                merges.len(),
                b - 1,
                "1-column bucket of {b} must emit b - 1 spanning edges"
            );
            assert_eq!(stats.posting_used, 2);
            assert_eq!(stats.dense_fallback, 0);
            assert_eq!(stats.pair_checks, (b - 1) * 2);
            drop(merges);
            budget.finish(&mut totals);
            assert_eq!(budget.held.load(Ordering::Relaxed), 0);
            let quadratic_pair_bytes = (b * (b - 1) / 2) * std::mem::size_of::<(Ex, Ex)>();
            assert!(
                totals.peak < b * 256 && totals.peak * 10 < quadratic_pair_bytes,
                "1-column bucket of {b} peak {} must stay linear (quadratic pairs alone would be {quadratic_pair_bytes} B)",
                totals.peak
            );
            eprintln!(
                "key_spanning_forest_1col_data b={b}: edges={} pair_checks={} peak_bytes={} elapsed_ms={:.2}",
                b - 1,
                stats.pair_checks,
                totals.peak,
                elapsed.as_secs_f64() * 1_000.0
            );
        }

        // 2,500-member 1-column object key bucket + callback-path DSU fallback check.
        let b_obj = 2_500usize;
        let mut obj_body = String::from("HasKey(:K (:r) ()) ");
        for i in 0..b_obj {
            obj_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) ObjectPropertyAssertion(:r :i{i} :shared_target) "
            ));
        }
        let sat = before_keys_many(&obj_body);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), b_obj - 1);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(stats.pair_checks, (b_obj - 1) * 2);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // Callback path (`budget = None`) on the same 2,500-member bucket must still
        // emit `b - 1` spanning edges and stop after `b - 1` checks per pass via DSU.
        let held = AtomicIsize::new(0);
        let cb = |delta: isize| {
            held.fetch_add(delta, Ordering::Relaxed);
            true
        };
        let (cb_merges, cb_stats) =
            key_match_test_hooks::with_stats(|| key_merges(ix, &Global(&sat.ctx), &cb).unwrap());
        assert_eq!(cb_merges.len(), b_obj - 1);
        assert_eq!(cb_stats.posting_used, 0);
        assert_eq!(cb_stats.dense_fallback, 2);
        assert_eq!(cb_stats.pair_checks, (b_obj - 1) * 2);
        drop(cb_merges);
        assert_eq!(held.load(Ordering::Relaxed), 0);

        // 2,500-member all-universal key spans the member set directly (`b - 1` edges).
        let mut univ_body = String::from(
            "Declaration(ObjectProperty(owl:topObjectProperty)) HasKey(:K (owl:topObjectProperty) ()) ",
        );
        for i in 0..b_obj {
            univ_body.push_str(&format!("ClassAssertion(:K :i{i}) "));
        }
        let sat = before_keys_many(&univ_body);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), b_obj - 1);
        assert_eq!(stats.posting_used, 0);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(stats.pair_checks, (b_obj - 1) * 2);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // End-to-end full classification on a 200-member 1-column bucket: the `b - 1`
        // spanning edges must merge all 200 individuals transitively.
        let b_full = 200usize;
        let mut full_body = String::from("HasKey(:K () (:d)) ClassAssertion(:Tag0 :i0) ");
        for i in 0..b_full {
            full_body.push_str(&format!(
                "ClassAssertion(:K :i{i}) DataPropertyAssertion(:d :i{i} \"same\"^^xsd:string) "
            ));
        }
        let mut sat = classified_keys(&full_body);
        let i0 = sat
            .interner
            .nominal(&crate::model::NamedIndividual::new("urn:key-owner:i0"));
        let tag0 = sat
            .interner
            .class(&crate::model::Class::new("urn:key-owner:Tag0"));
        for i in 1..b_full {
            let ik = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new(format!(
                    "urn:key-owner:i{i}"
                )));
            let mut merged = false;
            Global(&sat.ctx).with(ik, &mut |st, _| {
                merged = st.subs.contains(&i0) && st.subs.contains(&tag0);
            });
            assert!(
                merged,
                ":i{i} must transitively merge with :i0 and inherit :Tag0"
            );
        }
    }

    #[test]
    fn key_spanning_forest_dense_multi_column_and_unique_tail() {
        let limits = Limits {
            threads: 1,
            ..Limits::default()
        };

        // Part A: Single-valued dense multi-column key (500 individuals sharing identical
        // `(:r, :d1, :d2)` tuples) spans directly in `n - 1` edges via tuple grouping.
        let n = 500usize;
        let mut dense_multi = String::from("HasKey(:K (:r) (:d1 :d2)) ");
        for i in 0..n {
            dense_multi.push_str(&format!(
                "ClassAssertion(:K :i{i}) ObjectPropertyAssertion(:r :i{i} :t_common) \
                 DataPropertyAssertion(:d1 :i{i} \"c1\"^^xsd:string) \
                 DataPropertyAssertion(:d2 :i{i} \"c2\"^^xsd:string) "
            ));
        }
        let sat = before_keys_many(&dense_multi);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), n - 1);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(stats.pair_checks, (n - 1) * 2);
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // Part B: Single-valued dense prefix + unique final column (`:d3`): tuple grouping
        // produces only singleton buckets and performs 0 pair verifications.
        let mut unique_tail_sv = String::from("HasKey(:K (:r) (:d1 :d2 :d3)) ");
        for i in 0..n {
            unique_tail_sv.push_str(&format!(
                "ClassAssertion(:K :i{i}) ObjectPropertyAssertion(:r :i{i} :t_common) \
                 DataPropertyAssertion(:d1 :i{i} \"c1\"^^xsd:string) \
                 DataPropertyAssertion(:d2 :i{i} \"c2\"^^xsd:string) \
                 DataPropertyAssertion(:d3 :i{i} \"{i}\"^^xsd:integer) "
            ));
        }
        let sat = before_keys_many(&unique_tail_sv);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert!(merges.is_empty());
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(
            stats.pair_checks, 0,
            "single-valued dense prefix with unique tail must do 0 pair verifications"
        );
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // Part C: Multivalued dense prefix (`:d1..:d4`, with `:d1` multivalued) + unique
        // final column (`:d5`): selective probing finds `:d5` with 0 pair verifications.
        let n_mv = 200usize;
        let mut unique_tail_mv = String::from("HasKey(:K () (:d1 :d2 :d3 :d4 :d5)) ");
        for i in 0..n_mv {
            unique_tail_mv.push_str(&format!(
                "ClassAssertion(:K :i{i}) \
                 DataPropertyAssertion(:d1 :i{i} \"c1a\"^^xsd:string) \
                 DataPropertyAssertion(:d1 :i{i} \"c1b\"^^xsd:string) \
                 DataPropertyAssertion(:d2 :i{i} \"c2\"^^xsd:string) \
                 DataPropertyAssertion(:d3 :i{i} \"c3\"^^xsd:string) \
                 DataPropertyAssertion(:d4 :i{i} \"c4\"^^xsd:string) \
                 DataPropertyAssertion(:d5 :i{i} \"{i}\"^^xsd:integer) "
            ));
        }
        let sat = before_keys_many(&unique_tail_mv);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert!(merges.is_empty());
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(
            stats.pair_checks, 0,
            "multivalued dense prefix with unique tail must do 0 pair verifications"
        );
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);

        // Part D: Multivalued multi-column bucket with DSU + provisional-component stop:
        // All 64 members share `"m"` on `:d2` (max bucket 64), while 20 members share 2
        // values (`"b0"`, `"b1"`) on `:d1` (max bucket 20) and 44 members are unique on
        // `:d1`. Thus `:d1` wins posting selection over `:d2`. Bucket `"b0"` must stop
        // once its 20 components collapse to 1 (19 checks + 1 early exit) and bucket
        // `"b1"` must see 1 component on entry (0 checks + 1 early exit) -> 38 checks
        // and 4 bucket early exits across Pass 1 + Pass 2.
        let mut mv_stop = String::from("HasKey(:K () (:d1 :d2)) ");
        for i in 0..64 {
            mv_stop.push_str(&format!("ClassAssertion(:K :i{i}) "));
            if i < 20 {
                mv_stop.push_str(&format!(
                    "DataPropertyAssertion(:d1 :i{i} \"b0\"^^xsd:string) \
                     DataPropertyAssertion(:d1 :i{i} \"b1\"^^xsd:string) \
                     DataPropertyAssertion(:d2 :i{i} \"m\"^^xsd:string) "
                ));
            } else {
                mv_stop.push_str(&format!(
                    "DataPropertyAssertion(:d1 :i{i} \"u1-{i}\"^^xsd:string) \
                     DataPropertyAssertion(:d2 :i{i} \"m\"^^xsd:string) "
                ));
            }
        }
        let sat = before_keys_many(&mv_stop);
        let ix = sat.index.as_ref().unwrap();
        let mut totals = Totals::default();
        let budget = WorldBudget::start(&limits, None, 0, &mut totals).unwrap();
        let (merges, stats) = key_match_test_hooks::with_stats(|| {
            key_merges_reported(ix, &Global(&sat.ctx), Reporter::NamedDomain(&budget)).unwrap()
        });
        assert_eq!(merges.len(), 19);
        assert_eq!(stats.posting_used, 2);
        assert_eq!(stats.dense_fallback, 0);
        assert_eq!(
            stats.pair_checks, 38,
            "multivalued bucket must stop once all owners connect in DSU (19 per pass)"
        );
        assert_eq!(
            stats.bucket_early_exits, 4,
            "each pass must early-exit bucket 0 after 19 merges and skip bucket 1 on entry"
        );
        drop(merges);
        budget.finish(&mut totals);
        assert_eq!(budget.held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn key_spanning_forest_retraction_anchor_bridge_and_alternate_path() {
        let limits = Limits {
            threads: 1,
            el_only: true,
            ..Limits::default()
        };
        let check_equiv = |sat: &mut Saturation, a: &str, b: &str| -> bool {
            let na = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new(format!(
                    "urn:key-owner:{a}"
                )));
            let nb = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new(format!(
                    "urn:key-owner:{b}"
                )));
            let mut eq = false;
            Global(&sat.ctx).with(na, &mut |st, _| eq = st.subs.contains(&nb));
            eq
        };
        let check_tag = |sat: &mut Saturation, ind: &str, tag: &str| -> bool {
            let n = sat
                .interner
                .nominal(&crate::model::NamedIndividual::new(format!(
                    "urn:key-owner:{ind}"
                )));
            let c = sat
                .interner
                .class(&crate::model::Class::new(format!("urn:key-owner:{tag}")));
            let mut has = false;
            Global(&sat.ctx).with(n, &mut |st, _| has = st.subs.contains(&c));
            has
        };

        let mut bg = String::new();
        for i in 0..36 {
            bg.push_str(&format!(
                "ClassAssertion(:K :bg{i}) DataPropertyAssertion(:d :bg{i} \"bg-{i}\"^^xsd:string) "
            ));
        }

        // Scenario A: Retract the spanning-forest star anchor `:i0` from a 5-member clique
        // `{:i0..:i4}`. `:i0` must split off cleanly while `{:i1..:i4}` re-merge via fresh
        // evidence and match a fresh classification.
        let clique_common = "HasKey(:K () (:d)) \
            ClassAssertion(:K :i0) ClassAssertion(:Tag0 :i0) \
            ClassAssertion(:K :i1) ClassAssertion(:Tag1 :i1) DataPropertyAssertion(:d :i1 \"cluster\"^^xsd:string) \
            ClassAssertion(:K :i2) ClassAssertion(:Tag2 :i2) DataPropertyAssertion(:d :i2 \"cluster\"^^xsd:string) \
            ClassAssertion(:K :i3) ClassAssertion(:Tag3 :i3) DataPropertyAssertion(:d :i3 \"cluster\"^^xsd:string) \
            ClassAssertion(:K :i4) ClassAssertion(:Tag4 :i4) DataPropertyAssertion(:d :i4 \"cluster\"^^xsd:string) ";
        let anchor_assertion = "DataPropertyAssertion(:d :i0 \"cluster\"^^xsd:string) ";
        let full_a = owner_axioms(&format!("{clique_common}{anchor_assertion}{bg}"));
        let full_a_refs: Vec<_> = full_a.iter().map(|a| &a.kind).collect();
        let mut sat_a = Saturation::new();
        let out_a1 = sat_a.classify(&full_a_refs, None, &limits).unwrap();
        assert!(out_a1.complete && out_a1.consistent);
        assert_eq!(
            sat_a.el_deps.key_merges.len(),
            4,
            "5-member clique must track 4 spanning-forest KeyMergeDeps, not 10"
        );
        assert!(check_equiv(&mut sat_a, "i0", "i4") && check_tag(&mut sat_a, "i4", "Tag0"));

        let next_a = owner_axioms(&format!("{clique_common}{bg}"));
        let next_a_refs: Vec<_> = next_a.iter().map(|a| &a.kind).collect();
        let out_a2 = sat_a.classify(&next_a_refs, None, &limits).unwrap();
        let mut fresh_a = Saturation::new();
        let fresh_a_out = fresh_a.classify(&next_a_refs, None, &limits).unwrap();
        assert_eq!(out_a2.taxonomy, fresh_a_out.taxonomy);
        assert!(!check_equiv(&mut sat_a, "i0", "i1"));
        assert!(!check_tag(&mut sat_a, "i0", "Tag1") && !check_tag(&mut sat_a, "i1", "Tag0"));
        for other in ["i2", "i3", "i4"] {
            assert!(
                check_equiv(&mut sat_a, "i1", other) && check_tag(&mut sat_a, other, "Tag1"),
                ":i1 and :{other} must re-merge after anchor :i0 is retracted"
            );
        }
        assert_eq!(sat_a.el_deps.key_merges.len(), 3);

        // Scenario B: Retract the bridge assertion in a multivalued chain
        // `:a --v1--> :b --v2--> :c --v3--> :d` -> clean component split `{:a,:b}` vs `{:c,:d}`.
        let chain_common = "HasKey(:K () (:d)) \
            ClassAssertion(:K :a) ClassAssertion(:TagA :a) DataPropertyAssertion(:d :a \"v1\"^^xsd:string) \
            ClassAssertion(:K :b) ClassAssertion(:TagB :b) DataPropertyAssertion(:d :b \"v1\"^^xsd:string) \
            ClassAssertion(:K :c) ClassAssertion(:TagC :c) DataPropertyAssertion(:d :c \"v2\"^^xsd:string) DataPropertyAssertion(:d :c \"v3\"^^xsd:string) \
            ClassAssertion(:K :d) ClassAssertion(:TagD :d) DataPropertyAssertion(:d :d \"v3\"^^xsd:string) ";
        let bridge = "DataPropertyAssertion(:d :b \"v2\"^^xsd:string) ";
        let full_b = owner_axioms(&format!("{chain_common}{bridge}{bg}"));
        let full_b_refs: Vec<_> = full_b.iter().map(|a| &a.kind).collect();
        let mut sat_b = Saturation::new();
        let out_b1 = sat_b.classify(&full_b_refs, None, &limits).unwrap();
        assert!(out_b1.complete && out_b1.consistent);
        assert_eq!(sat_b.el_deps.key_merges.len(), 3);
        assert!(check_equiv(&mut sat_b, "a", "d") && check_tag(&mut sat_b, "a", "TagD"));

        let next_b = owner_axioms(&format!("{chain_common}{bg}"));
        let next_b_refs: Vec<_> = next_b.iter().map(|a| &a.kind).collect();
        let out_b2 = sat_b.classify(&next_b_refs, None, &limits).unwrap();
        let mut fresh_b = Saturation::new();
        let fresh_b_out = fresh_b.classify(&next_b_refs, None, &limits).unwrap();
        assert_eq!(out_b2.taxonomy, fresh_b_out.taxonomy);
        assert!(check_equiv(&mut sat_b, "a", "b") && check_tag(&mut sat_b, "a", "TagB"));
        assert!(check_equiv(&mut sat_b, "c", "d") && check_tag(&mut sat_b, "c", "TagD"));
        assert!(!check_equiv(&mut sat_b, "a", "c") && !check_equiv(&mut sat_b, "b", "c"));
        assert!(!check_tag(&mut sat_b, "a", "TagD") && !check_tag(&mut sat_b, "d", "TagA"));
        assert_eq!(sat_b.el_deps.key_merges.len(), 2);

        // Scenario C: Cycle `:a --v1--> :b --v2--> :c --v3--> :d --v4--> :a`.
        // Spanning forest keeps only 3 of the 4 cycle edges; breaking ANY edge in the
        // cycle must invalidate the component and re-merge all 4 via the surviving path.
        let cycle_parts = [
            "DataPropertyAssertion(:d :a \"v1\"^^xsd:string) ",
            "DataPropertyAssertion(:d :b \"v2\"^^xsd:string) ",
            "DataPropertyAssertion(:d :c \"v3\"^^xsd:string) ",
            "DataPropertyAssertion(:d :d \"v4\"^^xsd:string) ",
        ];
        let cycle_base = "HasKey(:K () (:d)) \
            ClassAssertion(:K :a) ClassAssertion(:TagA :a) DataPropertyAssertion(:d :a \"v4\"^^xsd:string) \
            ClassAssertion(:K :b) ClassAssertion(:TagB :b) DataPropertyAssertion(:d :b \"v1\"^^xsd:string) \
            ClassAssertion(:K :c) ClassAssertion(:TagC :c) DataPropertyAssertion(:d :c \"v2\"^^xsd:string) \
            ClassAssertion(:K :d) ClassAssertion(:TagD :d) DataPropertyAssertion(:d :d \"v3\"^^xsd:string) ";
        let full_cycle_str = format!(
            "{cycle_base}{}{}{}{}{bg}",
            cycle_parts[0], cycle_parts[1], cycle_parts[2], cycle_parts[3]
        );
        let full_c = owner_axioms(&full_cycle_str);
        let full_c_refs: Vec<_> = full_c.iter().map(|a| &a.kind).collect();
        for drop_idx in 0..cycle_parts.len() {
            let mut sat_c = Saturation::new();
            let out_c1 = sat_c.classify(&full_c_refs, None, &limits).unwrap();
            assert!(out_c1.complete && out_c1.consistent);
            assert_eq!(
                sat_c.el_deps.key_merges.len(),
                3,
                "4-cycle must track 3 spanning-forest edges"
            );
            let mut retracted = format!("{cycle_base}{bg}");
            for (idx, part) in cycle_parts.iter().enumerate() {
                if idx != drop_idx {
                    retracted.push_str(part);
                }
            }
            let next_c = owner_axioms(&retracted);
            let next_c_refs: Vec<_> = next_c.iter().map(|a| &a.kind).collect();
            let out_c2 = sat_c.classify(&next_c_refs, None, &limits).unwrap();
            let mut fresh_c = Saturation::new();
            let fresh_c_out = fresh_c.classify(&next_c_refs, None, &limits).unwrap();
            assert_eq!(out_c2.taxonomy, fresh_c_out.taxonomy);
            for other in ["b", "c", "d"] {
                assert!(
                    check_equiv(&mut sat_c, "a", other),
                    "drop_idx={drop_idx}: surviving alternate path must re-merge :a and :{other}"
                );
            }
            assert!(
                check_tag(&mut sat_c, "a", "TagD") && check_tag(&mut sat_c, "d", "TagA"),
                "drop_idx={drop_idx}: tags must still propagate across surviving path"
            );
            assert_eq!(sat_c.el_deps.key_merges.len(), 3);
        }
    }

    #[test]
    fn key_spanning_forest_posting_refusal_rollback_during_deps() {
        let unrestricted = Limits {
            threads: 1,
            ..Limits::default()
        };

        // Part A: Two-key ontology (`K1` emits 1 edge first so `pairs_mark > 0` and
        // `deps_mark > 0`; `K2` has a 20-member bucket emitting 19 spanning edges + 44
        // unique members). Triggering `RetryWithoutPosting` mid-bucket must roll back
        // `pairs`, `deps`, `seen_pairs`, `deps_debit`, and the temporary `KeyDsu` so the
        // retry preserves all 20 edges and all 20 `KeyMergeDep` records without losing
        // already-connected edges.
        let mut body_a = String::from(
            "HasKey(:K1 () (:d1)) HasKey(:K2 () (:d2)) \
             ClassAssertion(:K1 :p0) ClassAssertion(:K1 :p1) \
             DataPropertyAssertion(:d1 :p0 \"k1\"^^xsd:string) \
             DataPropertyAssertion(:d1 :p1 \"k1\"^^xsd:string) ",
        );
        for i in 0..64 {
            let v = if i < 20 {
                "cluster".to_owned()
            } else {
                format!("u-{i}")
            };
            body_a.push_str(&format!(
                "ClassAssertion(:K2 :i{i}) DataPropertyAssertion(:d2 :i{i} \"{v}\"^^xsd:string) "
            ));
        }

        // Part B: Single-valued multi-column key (`HasKey(:K (:r) (:d))`) where both
        // `order` and `tuples` `PostingStorage` buffers are live during `KeyMergeDep`
        // collection, triggering `RetryWithoutPosting` mid-bucket and rolling back cleanly.
        let mut body_b = String::from("HasKey(:K (:r) (:d)) ");
        for i in 0..64 {
            if i < 20 {
                body_b.push_str(&format!(
                    "ClassAssertion(:K :i{i}) ObjectPropertyAssertion(:r :i{i} :t_shared) \
                     DataPropertyAssertion(:d :i{i} \"shared\"^^xsd:string) "
                ));
            } else {
                body_b.push_str(&format!(
                    "ClassAssertion(:K :i{i}) ObjectPropertyAssertion(:r :i{i} :t{i}) \
                     DataPropertyAssertion(:d :i{i} \"u-{i}\"^^xsd:string) "
                ));
            }
        }

        for (label, body, expected_edges, posting_bytes) in [
            (
                "two-key 1-column bucket rollback",
                body_a,
                20usize,
                64 * std::mem::size_of::<u32>(),
            ),
            (
                "single-valued multi-column tuple rollback",
                body_b,
                19usize,
                64 * 4 * std::mem::size_of::<u32>(),
            ),
        ] {
            let sat = before_keys_many(&body);
            let ix = sat.index.as_ref().unwrap();
            let mut cal_totals = Totals::default();
            let cal_budget = WorldBudget::start(&unrestricted, None, 0, &mut cal_totals).unwrap();
            let cal_bound = |delta: isize| cal_budget.tell(delta);
            let ((cal_merges, cal_deps), cal_stats) = key_match_test_hooks::with_stats(|| {
                key_merges_with_deps(ix, &Global(&sat.ctx), &cal_bound, &cal_budget).unwrap()
            });
            assert_eq!(cal_merges.len(), expected_edges, "{label}: baseline edges");
            assert_eq!(
                cal_deps.as_ref().unwrap().0.len(),
                expected_edges,
                "{label}: baseline deps"
            );
            assert_eq!(cal_stats.posting_used, 2, "{label}: baseline posting");
            drop(cal_merges);
            drop(cal_deps);
            cal_budget.finish(&mut cal_totals);
            assert_eq!(cal_budget.held.load(Ordering::Relaxed), 0);

            let mut saw_rollback = false;
            let mut cap = cal_totals.peak.saturating_sub(16);
            let floor = cal_totals.peak.saturating_sub(posting_bytes * 2);
            while cap >= floor {
                let lim = Limits {
                    threads: 1,
                    max_memory: Some(cap),
                    ..Limits::default()
                };
                let mut totals = Totals::default();
                let budget = WorldBudget::start(&lim, None, 0, &mut totals).unwrap();
                let bound = |delta: isize| budget.tell(delta);
                let ((merges, opt_deps), stats) = key_match_test_hooks::with_stats(|| {
                    key_merges_with_deps(ix, &Global(&sat.ctx), &bound, &budget).unwrap()
                });
                assert_eq!(
                    merges.len(),
                    expected_edges,
                    "{label}: cap={cap} must preserve exact spanning-forest edge count"
                );
                if stats.dep_retry_without_posting >= 1 {
                    let (deps, _) = opt_deps
                        .as_ref()
                        .expect("rollback and retry without posting must keep KeyMergeDep");
                    assert_eq!(
                        deps.len(),
                        expected_edges,
                        "{label}: rolled-back retry must keep all {expected_edges} deps"
                    );
                    for dep in deps {
                        assert!(dep.real_deps.contains(&dep.a) && dep.real_deps.contains(&dep.b));
                    }
                    saw_rollback = true;
                }
                drop(merges);
                drop(opt_deps);
                budget.finish(&mut totals);
                assert_eq!(budget.held.load(Ordering::Relaxed), 0);
                assert!(totals.peak <= cap);
                if saw_rollback || cap < 32 {
                    break;
                }
                cap -= 32;
            }
            assert!(
                saw_rollback,
                "{label}: expected a tight cap to trigger posting refusal rollback and retry"
            );
        }
    }
}
