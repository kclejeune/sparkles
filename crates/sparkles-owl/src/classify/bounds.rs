//! Horn bounds for an ontology whose run of Tier D fell back and left axioms out.
//!
//! Let `O` be the ontology and `D` its axioms that are not Horn. The module builds two
//! kinds of Horn ontologies from `O` by rewriting the axioms of `D` and leaving every
//! other axiom as it is, and lets the Horn rules classify each of them in full.
//!
//! *The lower bound.* Every axiom of `L` is entailed by `O`: a disjunction in a positive
//! position is replaced by `owl:Thing` or by named classes that an earlier lower bound
//! proved above each of its disjuncts, an enumeration in a positive position by
//! `owl:Thing` or by named classes that an earlier lower bound proved of each of its
//! members, and a construct that is not Horn in a negative position is replaced by
//! `owl:Nothing`. So every subsumption, type and inconsistency of `L` holds in `O`.
//!
//! *An upper bound.* Every axiom of `O` is entailed by `U`: a disjunction in a positive
//! position is replaced by one of its disjuncts, an enumeration of data values or a union
//! of data ranges by one value or one operand, an at-most restriction of two or more by
//! an at-most restriction of one, and a construct that is not Horn in a negative position
//! by `owl:Thing`. A model of `U` is a model of `O`, so a consistent `U` proves `O`
//! consistent, and every subsumption and type of `O` holds in `U`. Each upper bound picks
//! its disjuncts by a different rule.
//!
//! *A guarded upper bound.* When no pick is consistent for every element, or the picks
//! leave the types of an individual apart, the bounds of [`guarded`] apply a pick only
//! to the elements that are not known to satisfy an axiom already. Such a bound proves
//! `O` consistent and bounds the types of the individuals as an upper bound does, and
//! it bounds the row of a class by the row of the class's probe.
//!
//! *Lemmas.* A lower bound also takes the Horn clauses that the axioms of `D` are read
//! as in [`guarded`], and the lemmas of the clauses that are not Horn: an element of a
//! class that the lower bound states disjoint from some disjuncts of a clause is in the
//! least classes above the disjuncts that are left. `O` entails each of them.
//!
//! *The sandwich.* For a class `C` that some consistent upper bound leaves satisfiable,
//! `L(C) ⊆ O(C) ⊆ U(C)` for every such bound, so `C` has its exact row in `L` when the
//! intersection of those rows adds no class to `L(C)`. The same holds for the named
//! types of an individual. A class that is unsatisfiable in `L` is unsatisfiable in `O`.
//! This is the scheme of the lower and upper bounds of PAGOdA (Zhou, Cuenca Grau, Nenov,
//! Kaminski and Horrocks, JAIR 2015), with the Horn rules in place of a Datalog engine.
//!
//! *The classes left.* Let `G` be the classes whose rows the bounds leave apart, `A` the
//! assertions and keys of `O` with its inclusions of an enumeration in a class, which
//! state a type of the members and hold wherever the enumeration is empty, and `M` the
//! bottom module of `G` in `O \ A`. When some
//! upper bound proved `O` consistent, no axiom of `O` holds the top object property
//! where a disjoint union can break it and `M` holds no individual, the argument of layer 3 of
//! [`crate::transform`]'s coverage gives `O(C) = M(C)` for every `C` of `G`. Take a
//! model `K` of `O` and a model `I` of `M` with an element of `C` outside `D`, and extend
//! `I` to a model `J` of the axioms of `O \ A` by making every name outside the module's
//! signature empty. In the disjoint union of `K` and `J`, with the individuals where `K`
//! has them, an expression has on `K`'s part the extension it has in `K`, and on `J`'s
//! part the extension it has in `J` with every nominal empty. The axioms of `M` hold no
//! nominal, and an axiom outside `M` is bottom-local, which no rule of locality bases on
//! a nominal being inhabited, so both parts satisfy `O \ A`, and `K` satisfies `A`. A
//! complete run of Tier D on `M`, which holds no assertion, then gives `G` its rows. The
//! top object property relates every two elements of the union, so an axiom that holds
//! it must be one that [`union_keeps`], and the bottom object property is empty in both
//! parts and in the union.
//!
//! *An inconsistent fallback.* A fallback that found its axioms inconsistent has the
//! ontology's verdict. When the first lower bound is consistent, a run of Tier D on the
//! axioms that the fallback took leaves no axiom out, and its inconsistency is the
//! answer.
//!
//! *The answer.* The Horn rules classify the last lower bound again with the named
//! hierarchy of `M` beside it. Every row and type they derive holds in `O`, the classes
//! and individuals outside `G` already had their exact rows, and each class of `G` gets
//! the row of `M`. Any run that leaves an axiom out withdraws the certificate, and the
//! caller keeps the answer of the fallback.
use super::certified::{Rows, Session, admit, sort};
use super::*;
use crate::transform::{LocalityIndex, Meter, Stopped, bottom_module_refs};
use AxiomKind as K;
use ClassExpression as C;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};

/// Try the terminology module before a small batch would have to include
/// the assertions of a large input or of many individuals linked to nominals.
fn prefer_early_terminology(rows: usize, individuals: usize, individual_free: bool) -> bool {
    (!individual_free && individuals >= 64) || rows >= 200_000
}

/// Maximum size of a module considered for an early full tableau.
pub(super) const FULL_TABLEAU_CAP: usize = 3_500;

pub(super) fn enabled(limits: &Limits) -> bool {
    limits.bounds
}

/// The most upper bounds, each with its own pick of disjuncts.
const UPPERS: usize = 4;
/// The most guarded upper bounds, each with its own pick of disjuncts.
const GUARDED: usize = 4;
/// The most guarded upper bounds whose picks avoid the classes that the bounds add.
const AVOIDING: usize = 8;
/// The most lower bounds refined by the common superclasses of an earlier one.
const ROUNDS: usize = 4;
/// The most nodes of a lower bound whose plain upper bounds are compared with it after
/// each pick, so that the picks end with the first bound that closes every row.
const CLOSED_EARLY_NODES: usize = 4096;
/// The most nodes of one axiom's expressions that a rewrite visits.
const EXPR_NODES: usize = 32_768;
/// The most entries of the rows that the closures and comparisons of one call read.
const ROW_WORK: usize = 1 << 29;

/// B ≡ ∃R.F and transitivity give ∃R.B ⊑ B. The reverse inclusion
/// follows from B ⊑ ∃S.B with S ⊑ R. When both hold for every member
/// of a union U, X ≡ ∃R.U entails X ≡ U and ∃R.X ⊑ X. Conversely,
/// X ≡ U gives X ⊑ ∃R.U by the self existentials, and ∃R.X ⊑ X
/// gives ∃R.U ⊑ X. Keep this last inclusion even when the definitions
/// refer to one another. The split bound can now guard X at the source.
fn closed_unions<'a>(
    rows: &[&K],
    triggers: &mut [&'a K],
    base: &mut Vec<&'a K>,
    made: &'a mut MeteredAxioms<'_>,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    fn definition(k: &K) -> Option<(&Class, &ObjectPropertyExpression, &C)> {
        let K::EquivalentClasses(cs) = k else {
            return None;
        };
        if cs.len() != 2 {
            return None;
        }
        let (C::Class(x), C::ObjectSomeValuesFrom(p, f)) = (cs.first()?, cs.last()?) else {
            return None;
        };
        Some((x, p, f))
    }
    let tick = || s.spend_with_poll_interval(1, 32);
    let mut scratch = Held::new(s.meter);
    let mut roles = FxHashMap::default();
    let mut links = FxHashMap::<_, Vec<_>>::default();
    let mut defined = FxHashMap::default();
    for &k in triggers.iter() {
        if !tick()? {
            return Ok(false);
        }
        if let Some((_, r, C::ObjectUnionOf(cs))) = definition(k)
            && (2..=16).contains(&cs.len())
        {
            scratch.map_entry(&mut roles, r, s)?;
            for c in cs {
                if !tick()? {
                    return Ok(false);
                }
                if let C::Class(a) = c {
                    scratch.map_entry(&mut links, a, s)?;
                    scratch.map_entry(&mut defined, (a, r), s)?;
                }
            }
        }
    }
    if roles.is_empty() {
        return Ok(true);
    }
    // Keep common existential consequences as restrictions. A shared
    // named superclass alone cannot feed a transitive chain through X.
    let union = |k: &'a K| match k {
        K::EquivalentClasses(cs) if cs.len() == 2 => match (cs.first(), cs.last()) {
            (Some(C::Class(x)), Some(C::ObjectUnionOf(arms))) if (2..=16).contains(&arms.len()) => {
                Some((x, arms))
            }
            _ => None,
        },
        _ => None,
    };
    let mut restrictions = FxHashMap::<_, Vec<&C>>::default();
    for &k in triggers.iter() {
        if !tick()? {
            return Ok(false);
        }
        if let Some((_, arms)) = union(k) {
            for arm in arms {
                if !tick()? {
                    return Ok(false);
                }
                if let C::Class(a) = arm {
                    scratch.map_entry(&mut restrictions, a, s)?;
                }
            }
        }
    }
    let mut sub = FxHashMap::<_, ()>::default();
    for &k in rows {
        if !tick()? {
            return Ok(false);
        }
        if let K::SubClassOf(C::Class(a), e @ C::ObjectSomeValuesFrom(_, f)) = k
            && matches!(f.as_ref(), C::Class(_))
            && let Some(es) = restrictions.get_mut(a)
        {
            scratch.push_vec(es, e, s)?;
        }
        match k {
            K::TransitiveObjectProperty(r) => {
                if let Some(v) = roles.get_mut(r) {
                    *v = true;
                }
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(p), r)
                if roles.contains_key(r) =>
            {
                scratch.map_entry(&mut sub, (p, r), s)?;
            }
            K::SubClassOf(C::Class(a), C::ObjectSomeValuesFrom(p, f)) if matches!(f.as_ref(), C::Class(b) if a == b) => {
                if let Some(ps) = links.get_mut(a) {
                    scratch.push_vec(ps, p, s)?;
                }
            }
            _ => {
                if let Some((a, r, _)) = definition(k)
                    && let Some(v) = defined.get_mut(&(a, r))
                {
                    *v = true;
                }
            }
        }
    }
    let mut changed = Vec::new();
    'next: for (i, &k) in triggers.iter().enumerate() {
        if !tick()? {
            return Ok(false);
        }
        let Some((x, r, u @ C::ObjectUnionOf(cs))) = definition(k) else {
            continue;
        };
        if !(2..=16).contains(&cs.len()) || !roles[r] {
            continue;
        }
        for c in cs {
            if !tick()? {
                return Ok(false);
            }
            let C::Class(a) = c else {
                continue 'next;
            };
            if !defined[&(a, r)] {
                continue 'next;
            }
            let mut ok = false;
            for &p in &links[a] {
                if !tick()? {
                    return Ok(false);
                }
                if p == r || sub.contains_key(&(p, r)) {
                    ok = true;
                    break;
                }
            }
            if !ok {
                continue 'next;
            }
        }
        let mut staging = Held::new(s.meter);
        staging.grow(dl_reduce::axiom_retained_heap_bytes(k).saturating_mul(2), s)?;
        let x = C::Class(x.clone());
        made.push(K::EquivalentClasses([x.clone(), u.clone()].into()), s)?;
        made.push(
            K::SubClassOf(C::ObjectSomeValuesFrom(r.clone(), Box::new(x.clone())), x),
            s,
        )?;
        scratch.push_vec(&mut changed, i, s)?;
    }
    let paired = made.len();
    for &k in triggers.iter() {
        if !tick()? {
            return Ok(false);
        }
        let Some((x, arms)) = union(k) else { continue };
        let Some(C::Class(first)) = arms.first() else {
            continue;
        };
        'candidate: for &e in &restrictions[first] {
            if !tick()? {
                return Ok(false);
            }
            for arm in arms.iter().skip(1) {
                if !tick()? {
                    return Ok(false);
                }
                let C::Class(a) = arm else {
                    continue 'candidate;
                };
                let mut found = false;
                for &other in &restrictions[a] {
                    if !tick()? {
                        return Ok(false);
                    }
                    if e == other {
                        found = true;
                        break;
                    }
                }
                if !found {
                    continue 'candidate;
                }
            }
            let mut staging = Held::new(s.meter);
            staging.grow(
                x.as_str()
                    .len()
                    .saturating_add(dl_reduce::ce_retained_bytes_poll(e, &mut |_| {
                        poll(s.limits)
                    })?),
                s,
            )?;
            made.push(K::SubClassOf(C::Class(x.clone()), e.clone()), s)?;
        }
    }
    for k in &made.as_slice()[paired..] {
        if !tick()? {
            return Ok(false);
        }
        s.push(base, k)?;
    }
    for (i, k) in changed
        .into_iter()
        .zip(made.as_slice()[..paired].as_chunks::<2>().0)
    {
        if !tick()? {
            return Ok(false);
        }
        triggers[i] = &k[0];
        s.push(base, &k[1])?;
    }
    Ok(true)
}

fn thing() -> C {
    C::Class(Class::thing())
}

fn nothing() -> C {
    C::Class(Class::nothing())
}

fn is(c: &C, iri: &str) -> bool {
    matches!(c, C::Class(k) if k.as_str() == iri)
}

/// All single-parent siblings have the same strict ancestors. Store their
/// sorted row once and share its range, including when a guard is hidden.
/// Ordered chains can also reuse each preceding row as an exact prefix.
/// Offsets address the aggregate payload, which can exceed u32 even though
/// node identifiers cannot.
struct Ancestors {
    ranges: Vec<std::ops::Range<usize>>,
    ids: Vec<u32>,
}

impl Ancestors {
    fn new(n: usize) -> Self {
        Self {
            ranges: vec![0..0; n],
            ids: Vec::new(),
        }
    }

    fn get(&self, n: usize) -> Option<&[u32]> {
        self.ranges.get(n).map(|r| &self.ids[r.clone()])
    }

    fn iter(&self) -> impl Iterator<Item = &[u32]> {
        self.ranges.iter().map(|r| &self.ids[r.clone()])
    }
}

impl std::ops::Index<usize> for Ancestors {
    type Output = [u32];
    fn index(&self, n: usize) -> &[u32] {
        &self.ids[self.ranges[n].clone()]
    }
}

/// The rows of every satisfiable node of a taxonomy: the nodes above it, sorted.
struct Closure {
    above: Ancestors,
    top: u32,
    bottom: u32,
}

impl Closure {
    fn has(&self, node: u32, other: u32) -> bool {
        node == other
            || other == self.top
            || self.above[node as usize].binary_search(&other).is_ok()
    }
}

/// Read parent usage at dispatch, when the KB and all shared inputs are live.
/// The coordinator does not mutate its meter while the workers are running.
struct ParallelAdmit<'a> {
    limits: &'a Limits,
    admitted: &'a AtomicUsize,
    retained: usize,
    shared_peak: AtomicUsize,
    threads: usize,
}

type WorkerResult<R> = Result<Option<R>, Error>;

impl<'a> ParallelAdmit<'a> {
    fn new(session: &'a Session<'a>, retained: usize) -> Self {
        Self {
            limits: session.limits,
            admitted: session.admitted,
            retained,
            shared_peak: AtomicUsize::new(session.peak.get()),
            threads: if session.limits.charge.is_some() {
                1
            } else {
                threads_of(session.limits).clamp(1, 8)
            },
        }
    }

    fn dispatch<'m, R: Send>(
        &self,
        n: usize,
        work: &mut usize,
        s: &Scratch<'m>,
        f: impl Fn(usize, &Scratch<'_>, &mut usize) -> WorkerResult<R> + Sync,
    ) -> Result<(Vec<WorkerResult<R>>, Held<'m>), Error> {
        debug_assert!(n > 0 && n <= self.threads);
        let mut held = Held::new(s.meter);
        let mut results = Vec::new();
        held.reserve_vec(&mut results, n, s)?;
        held.grow(
            n.saturating_mul(size_of::<std::thread::ScopedJoinHandle<'_, WorkerResult<R>>>()),
            s,
        )?;
        let base = self.retained.saturating_add(s.meter.mark());
        let live = AtomicUsize::new(base);
        let steps = AtomicUsize::new(0);
        let scans = AtomicUsize::new(0);
        let available = *work;
        let rows = ROW_WORK.saturating_sub(s.work.get());
        let run = |i: usize| {
            let peak = Cell::new(0usize);
            let accept = |used: usize| {
                let delta = used.saturating_sub(peak.get());
                let Ok(old) = live.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    v.checked_add(delta)
                        .filter(|&total| self.limits.max_memory.is_none_or(|m| total <= m))
                }) else {
                    return false;
                };
                peak.set(used);
                self.shared_peak.fetch_max(old + delta, Ordering::Relaxed);
                self.admitted.fetch_max(old + delta, Ordering::Relaxed);
                true
            };
            let meter = Meter::new(Some(&accept));
            let share = |total: usize| total / n + usize::from(i < total % n);
            let start = ROW_WORK - share(rows);
            let ws = Scratch {
                meter: &meter,
                limits: self.limits,
                work: Cell::new(start),
            };
            let mut left = share(available);
            let result = f(i, &ws, &mut left);
            steps.fetch_add(share(available) - left, Ordering::Relaxed);
            scans.fetch_add(
                ws.work.get().saturating_sub(start).min(share(rows)),
                Ordering::Relaxed,
            );
            // Successful workers leave only returned buffers on their ledger.
            let kept = if matches!(result, Ok(Some(_))) {
                meter.mark()
            } else {
                0
            };
            live.fetch_sub(peak.get() - kept, Ordering::Relaxed);
            result
        };
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(n);
            for i in 0..n {
                let run = &run;
                handles.push(scope.spawn(move || run(i)));
            }
            for handle in handles {
                results.push(handle.join().expect("tableau worker panicked"));
            }
        });
        *work -= steps.into_inner();
        s.work.set(s.work.get().saturating_add(scans.into_inner()));
        // Join the entire wave before a decline, memory refusal or conclusive
        // answer can mask a caller stop from another shard.
        for result in &results {
            if let Err(stop @ (Error::Cancelled | Error::Timeout)) = result {
                return Err(stop.clone());
            }
        }
        held.grow(live.into_inner() - base, s)?;
        Ok((results, held))
    }

    fn sync_peak(&self, session: &Session<'_>) {
        session.peak.set(
            session
                .peak
                .get()
                .max(self.shared_peak.load(Ordering::Relaxed)),
        );
    }
}

/// Debit attempts even if they decline or return a caller error.
fn with_work<R>(spent: &Cell<usize>, limit: usize, f: impl FnOnce(&mut usize) -> R) -> R {
    let start = limit.saturating_sub(spent.get());
    let mut left = start;
    let result = f(&mut left);
    spent.set(spent.get() + (start - left));
    result
}

struct Scratch<'a> {
    meter: &'a Meter<'a>,
    limits: &'a Limits,
    work: Cell<usize>,
}

impl Scratch<'_> {
    /// Charges entries read, polls, and says whether the call is still within its bound.
    fn spend(&self, n: usize) -> Result<bool, Error> {
        self.spend_with_poll_interval(n, RANGE_POLL_STEP)
    }

    /// Charge even a block that took the caller over budget. Poll at each crossed interval.
    fn spend_with_poll_interval(&self, n: usize, interval: usize) -> Result<bool, Error> {
        let before = self.work.get();
        let now = before.saturating_add(n);
        self.work.set(now);
        if before / interval != now / interval {
            poll(self.limits)?;
        }
        Ok(now <= ROW_WORK)
    }

    /// Reserve work before a scan. A refused scan reads nothing and leaves the
    /// remaining budget available to the final guard. Always poll on refusal.
    fn spend_and_poll(&self, n: usize) -> Result<bool, Error> {
        poll(self.limits)?;
        let now = self.work.get().saturating_add(n);
        if now > ROW_WORK {
            return Ok(false);
        }
        self.work.set(now);
        Ok(true)
    }

    fn grow(&self, bytes: usize) -> Result<(), Error> {
        admit(self.meter.grow(bytes), self.limits)
    }

    fn push<T>(&self, v: &mut Vec<T>, x: T) -> Result<(), Error> {
        admit(self.meter.push(v, x), self.limits)
    }

    fn reserve<T>(&self, v: &mut Vec<T>, additional: usize) -> Result<(), Error> {
        admit(self.meter.reserve(v, additional), self.limits)
    }

    fn hash_set_insert<T: Eq + std::hash::Hash>(
        &self,
        set: &mut FxHashSet<T>,
        val: T,
    ) -> Result<bool, Error> {
        match self.meter.hash_set_insert(set, val) {
            Some(inserted) => Ok(inserted),
            None => Err(admit(false, self.limits).unwrap_err()),
        }
    }

    fn hash_map_entry<'b, Key: Eq + std::hash::Hash, V: Default>(
        &self,
        map: &'b mut FxHashMap<Key, V>,
        key: Key,
    ) -> Result<&'b mut V, Error> {
        match self.meter.hash_map_entry(map, key) {
            Some(v) => Ok(v),
            None => Err(admit(false, self.limits).unwrap_err()),
        }
    }

    fn hash_map_insert<Key: Eq + std::hash::Hash, V>(
        &self,
        map: &mut FxHashMap<Key, V>,
        key: Key,
        val: V,
    ) -> Result<(), Error> {
        admit(self.meter.hash_map_insert(map, key, val), self.limits)
    }
}

fn closure_bytes(c: &Closure) -> usize {
    vec_bytes(&c.above.ranges).saturating_add(vec_bytes(&c.above.ids))
}

/// The rows of a taxonomy. With `plain` a row leaves out the nodes that hold only
/// classes that a guarded bound makes up, which no reader of a bound's rows asks for,
/// and keeps what is above them.
fn closure(tax: &Taxonomy, plain: bool, s: &Scratch<'_>) -> Result<Option<Closure>, Error> {
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    let nodes = tax.nodes();
    let n = nodes.len();
    if n >= u32::MAX as usize {
        return Ok(None);
    }
    let mut made_up: Vec<bool> = Vec::new();
    if plain {
        s.grow(n)?;
        made_up = vec![false; n];
        for node in nodes {
            if !s.spend_with_poll_interval(1usize.saturating_add(node.classes.len()), 64)? {
                return Ok(None);
            }
        }
        let limits = s.limits;
        fill_rows(&mut made_up, limits, MIN_CLASSES, |x, flag| {
            *flag = !nodes[x].classes.is_empty();
            for (i, c) in nodes[x].classes.iter().enumerate() {
                if i % 64 == 63 {
                    poll(limits)?;
                }
                if !guarded::ours(c.as_str()) {
                    *flag = false;
                    break;
                }
            }
            Ok(())
        })?;
    }
    let (Some(top), Some(bottom)) = (
        tax.node_of_iri(crate::vocab::OWL_THING),
        tax.node_of_iri(crate::vocab::OWL_NOTHING),
    ) else {
        return Ok(None);
    };
    // the state of each node and a stack no deeper than the nodes, freed with the row
    // in hand when the rows are done
    let scratch = n.saturating_mul(1 + size_of::<(u32, u32)>());
    s.grow(
        n.saturating_mul(size_of::<std::ops::Range<usize>>())
            .saturating_add(scratch),
    )?;
    let mut above = Ancestors::new(n);
    // 0 not met, 1 on the stack, 2 done
    let mut state = vec![0u8; n];
    state[bottom] = 2;
    let mut stack: Vec<(u32, u32)> = Vec::with_capacity(n);
    let mut row: Vec<u32> = Vec::new();
    // Multi-parent leaves cannot be dependencies of another row. Defer
    // them until every parent has a stable range. Thin DAGs keep the DFS.
    let mut parallel = n >= MIN_CLASSES && threads_of(s.limits) > 1 && s.limits.charge.is_none();
    let mut deferred = 0usize;
    let mut starts = 0..n;
    loop {
        let Some(start) = starts.next() else {
            if deferred == 0 {
                break;
            }
            if deferred >= MIN_CLASSES
                && close_leaves(&mut above, &state, nodes, &made_up, deferred, s)?
            {
                if s.work.get() > ROW_WORK {
                    return Ok(None);
                }
                break;
            }
            // Scratch refused or too few independent rows. Their parents
            // are complete and the original row builder can take over.
            starts = 0..n;
            parallel = false;
            deferred = 0;
            for flag in &mut state {
                scan.step()?;
                if *flag == 3 {
                    *flag = 0;
                }
            }
            continue;
        };
        scan.step()?;
        if state[start] != 0 {
            continue;
        }
        if parallel && nodes[start].parents.len() > 1 && nodes[start].children.is_empty() {
            state[start] = 3;
            deferred += 1;
            continue;
        }
        state[start] = 1;
        stack.push((start as u32, 0));
        while let Some(frame) = stack.last_mut() {
            scan.step()?;
            if !s.spend(1)? {
                return Ok(None);
            }
            let x = frame.0;
            let parents = &nodes[x as usize].parents;
            if let Some(&p) = parents.get(frame.1 as usize) {
                frame.1 += 1;
                match state[p] {
                    0 => {
                        state[p] = 1;
                        stack.push((p as u32, 0));
                    }
                    // a taxonomy has no cycle, and a row over one would not end
                    1 => return Ok(None),
                    _ => {}
                }
                continue;
            }
            row.clear();
            match parents.as_slice() {
                [] => {}
                &[p] => {
                    if p == bottom {
                        return Ok(None);
                    }
                    // A completed sibling with exactly this parent has
                    // already paid for and populated the row we need.
                    if let Some(&sib) = nodes[p].children.first()
                        && state[sib] == 2
                        && sib != bottom
                        && nodes[sib].parents.as_slice() == [p]
                    {
                        above.ranges[x as usize] = above.ranges[sib].clone();
                        state[x as usize] = 2;
                        stack.pop();
                        continue;
                    }
                    if made_up.get(p).copied().unwrap_or(false) {
                        above.ranges[x as usize] = above.ranges[p].clone();
                        state[x as usize] = 2;
                        stack.pop();
                        continue;
                    }
                    let ap = &above[p];
                    if !s.spend(1 + ap.len())? {
                        return Ok(None);
                    }
                    let pu = p as u32;
                    // Extend the final payload range only when adding p
                    // preserves sorted order. The parent's range remains
                    // unchanged, as do any siblings already sharing it.
                    if above.ranges[p].end == above.ids.len() && ap.last().is_none_or(|&v| v < pu) {
                        s.push(&mut above.ids, pu)?;
                        above.ranges[x as usize] = above.ranges[p].start..above.ids.len();
                        state[x as usize] = 2;
                        stack.pop();
                        continue;
                    }
                    s.reserve(&mut row, 1 + ap.len())?;
                    let pos = ap.partition_point(|&v| v < pu);
                    for &v in &ap[..pos] {
                        scan.step()?;
                        row.push(v);
                    }
                    row.push(pu);
                    for &v in &ap[pos..] {
                        scan.step()?;
                        row.push(v);
                    }
                }
                &[p0, p1] => {
                    if p0 == bottom || p1 == bottom {
                        return Ok(None);
                    }
                    let a0 = &above[p0];
                    let a1 = &above[p1];
                    if !s.spend(2 + a0.len() + a1.len())? {
                        return Ok(None);
                    }
                    let inc0 = !made_up.get(p0).copied().unwrap_or(false);
                    let inc1 = !made_up.get(p1).copied().unwrap_or(false);
                    s.reserve(
                        &mut row,
                        usize::from(inc0) + usize::from(inc1) + a0.len() + a1.len(),
                    )?;
                    let mut i0 = 0usize;
                    let mut i1 = 0usize;

                    while i0 < a0.len() && i1 < a1.len() {
                        scan.step()?;
                        let v0 = a0[i0];
                        let v1 = a1[i1];
                        if v0 < v1 {
                            row.push(v0);
                            i0 += 1;
                        } else if v1 < v0 {
                            row.push(v1);
                            i1 += 1;
                        } else {
                            row.push(v0);
                            i0 += 1;
                            i1 += 1;
                        }
                    }
                    if i0 < a0.len() {
                        for &v in &a0[i0..] {
                            scan.step()?;
                            row.push(v);
                        }
                    } else if i1 < a1.len() {
                        for &v in &a1[i1..] {
                            scan.step()?;
                            row.push(v);
                        }
                    }
                    if inc0 {
                        let v = p0 as u32;
                        let pos = row.partition_point(|&e| e < v);
                        if row.get(pos) != Some(&v) {
                            row.insert(pos, v);
                        }
                    }
                    if inc1 {
                        let v = p1 as u32;
                        let pos = row.partition_point(|&e| e < v);
                        if row.get(pos) != Some(&v) {
                            row.insert(pos, v);
                        }
                    }
                }
                _ => {
                    for &p in parents {
                        if p == bottom {
                            return Ok(None);
                        }
                        if !s.spend(1 + above[p].len())? {
                            return Ok(None);
                        }
                        s.reserve(&mut row, 1 + above[p].len())?;
                        if !made_up.get(p).copied().unwrap_or(false) {
                            row.push(p as u32);
                        }
                        for &v in &above[p] {
                            scan.step()?;
                            row.push(v);
                        }
                    }
                    sort(&mut row, s.limits)?;
                    row.dedup();
                }
            }
            let start = above.ids.len();
            s.reserve(&mut above.ids, row.len())?;
            for chunk in row.chunks(256) {
                scan.step()?;
                above.ids.extend_from_slice(chunk);
            }
            above.ranges[x as usize] = start..above.ids.len();
            state[x as usize] = 2;
            stack.pop();
        }
    }
    s.meter.free(
        scratch
            .saturating_add(vec_bytes(&row))
            .saturating_add(made_up.len()),
    );
    Ok(Some(Closure {
        above,
        top: top as u32,
        bottom: bottom as u32,
    }))
}

#[cfg(test)]
thread_local! {
    static FOLD_BASE: Cell<usize> = const { Cell::new(0) };
    static SIZED_ROWS: Cell<usize> = const { Cell::new(0) };
}

/// A refused batch leaves the DFS input untouched. Each worker owns one
/// pre-sized merge buffer and reads only the completed prefix of the DAG.
fn close_leaves(
    above: &mut Ancestors,
    state: &[u8],
    nodes: &[taxonomy::Node],
    hidden: &[bool],
    count: usize,
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let mut scratch = Held::new(s.meter);
    let remaining = ROW_WORK.saturating_sub(s.work.get());
    if count > remaining {
        return Ok(false);
    }
    let mut batch: Vec<(usize, Vec<u32>)> = Vec::new();
    if scratch.reserve_vec(&mut batch, count, s).is_err() {
        return Ok(false);
    }
    let limits = s.limits;
    let mut scan = TerminologyScan { limits, steps: 0 };
    let mut work = 0usize;
    for (x, &flag) in state.iter().enumerate() {
        scan.step()?;
        if flag != 3 {
            continue;
        }
        #[cfg(test)]
        SIZED_ROWS.with(|v| v.set(v.get().saturating_add(1)));
        let parents = &nodes[x].parents;
        let mut len = parents.len();
        work = work
            .saturating_add(1)
            .saturating_add(parents.len().saturating_mul(2));
        if work > remaining {
            return Ok(false);
        }
        for &p in parents {
            scan.step()?;
            if state[p] != 2 || p == taxonomy::BOTTOM_NODE {
                return Ok(false);
            }
            let ancestors = above[p].len();
            work = work.saturating_add(ancestors);
            if work > remaining {
                return Ok(false);
            }
            len = len.saturating_add(ancestors);
        }
        if scratch
            .grow(len.saturating_mul(size_of::<u32>()), s)
            .is_err()
        {
            return Ok(false);
        }
        batch.push((x, Vec::with_capacity(len)));
    }
    fill_rows(&mut batch, limits, MIN_CLASSES / 2, |_, (x, row)| {
        let mut scan = TerminologyScan { limits, steps: 0 };
        for &p in &nodes[*x].parents {
            scan.step()?;
            if !hidden.get(p).copied().unwrap_or(false) {
                row.push(p as u32);
            }
            for &e in &above[p] {
                scan.step()?;
                row.push(e);
            }
        }
        scan.sort_unique(row)
    })?;
    let mut added = 0usize;
    for (_, row) in &batch {
        scan.step()?;
        added = added.saturating_add(row.len());
    }
    if s.reserve(&mut above.ids, added).is_err() {
        return Ok(false);
    }
    if !s.spend(work)? {
        return Ok(true);
    }
    for (x, row) in batch {
        scan.step()?;
        let start = above.ids.len();
        for block in row.chunks(64) {
            poll(limits)?;
            above.ids.extend_from_slice(block);
        }
        above.ranges[x] = start..above.ids.len();
    }
    Ok(true)
}

/// The named classes that a lower bound proved above every disjunct of a union.
struct Common<'t> {
    tax: &'t Taxonomy,
    rows: &'t Closure,
    /// the named individuals, sorted, and the lower bound's types as pairs of an
    /// individual and a node, sorted
    names: &'t [&'t NamedIndividual],
    types: &'t [u64],
    s: &'t Scratch<'t>,
    /// what stopped the read of a union, a cancellation, a deadline or a refusal of
    /// memory, for the rewrite's caller to return
    stopped: RefCell<Option<Error>>,
}

impl Common<'_> {
    /// The classes above every disjunct of `cs`, or `None` for a union that has none
    /// below `owl:Thing`, that a disjunct of another form keeps open or whose rows pass
    /// the call's bound. A stop is kept in [`Common::stopped`].
    fn of(&self, cs: &BTreeSet<C>) -> Option<C> {
        let mut held = 0;
        let found = self.least(cs, &mut held);
        self.s.meter.free(held);
        found.unwrap_or_else(|e| {
            self.stopped.borrow_mut().get_or_insert(e);
            None
        })
    }

    /// The classes that the lower bound proved of every member of an enumeration, or
    /// `None` for an enumeration that has none below `owl:Thing`, that holds an
    /// individual without a name or whose types pass the call's bound. A stop is kept
    /// in [`Common::stopped`].
    fn of_members(&self, is: &BTreeSet<Individual>) -> Option<C> {
        let mut held = 0;
        let found = self.typed(is, &mut held);
        self.s.meter.free(held);
        found.unwrap_or_else(|e| {
            self.stopped.borrow_mut().get_or_insert(e);
            None
        })
    }

    /// `held` takes the bytes of the row in hand, which the caller frees.
    fn typed(&self, is: &BTreeSet<Individual>, held: &mut usize) -> Result<Option<C>, Error> {
        let mut common: Option<Vec<u32>> = None;
        for i in is {
            let Individual::Named(name) = i else {
                return Ok(None);
            };
            let Ok(at) = self
                .names
                .binary_search_by(|n| n.as_str().cmp(name.as_str()))
            else {
                return Ok(None);
            };
            let at = at as u64;
            let from = self.types.partition_point(|&p| p >> 32 < at);
            let to = self.types.partition_point(|&p| p >> 32 <= at);
            let mine = &self.types[from..to];
            if !self.s.spend(mine.len() + 1)? {
                return Ok(None);
            }
            let node = |p: &u64| (p & u32::MAX as u64) as u32;
            common = Some(match common {
                None => {
                    let bytes = mine.len() * size_of::<u32>();
                    self.s.grow(bytes)?;
                    *held = bytes;
                    mine.iter().map(node).collect()
                }
                Some(mut v) => {
                    v.retain(|&m| mine.binary_search_by(|p| node(p).cmp(&m)).is_ok());
                    v
                }
            });
        }
        match common {
            Some(common) => self.lowest(common),
            None => Ok(None),
        }
    }

    /// `held` takes the bytes of the row in hand, which the caller frees.
    fn least(&self, cs: &BTreeSet<C>, held: &mut usize) -> Result<Option<C>, Error> {
        let mut common: Option<Vec<u32>> = None;
        for c in cs {
            let C::Class(k) = c else { return Ok(None) };
            let Some(n) = self.tax.node_of(k) else {
                return Ok(None);
            };
            let n = n as u32;
            // a disjunct that the lower bound proved empty adds nothing to the union
            if n == self.rows.bottom {
                continue;
            }
            let above = &self.rows.above[n as usize];
            if !self.s.spend(above.len() + 1)? {
                return Ok(None);
            }
            common = Some(match common {
                None => {
                    let bytes = (above.len() + 1) * size_of::<u32>();
                    self.s.grow(bytes)?;
                    *held = bytes;
                    let mut v = Vec::with_capacity(above.len() + 1);
                    v.extend_from_slice(above);
                    if let Err(at) = v.binary_search(&n) {
                        v.insert(at, n);
                    }
                    v
                }
                Some(mut v) => {
                    v.retain(|&m| m == n || above.binary_search(&m).is_ok());
                    v
                }
            });
        }
        let Some(common) = common else {
            return Ok(Some(nothing()));
        };
        self.lowest(common)
    }

    /// The classes of the nodes of `common` that have no other node of it below them.
    fn lowest(&self, common: Vec<u32>) -> Result<Option<C>, Error> {
        let mut least = Vec::new();
        for &m in &common {
            if m == self.rows.top {
                continue;
            }
            if !self.s.spend(common.len())? {
                return Ok(None);
            }
            // a common class with another common class below it adds nothing
            let covered = common
                .iter()
                .any(|&o| o != m && self.rows.above[o as usize].binary_search(&m).is_ok());
            if !covered {
                let Some(class) = self.tax.node(m as usize).classes.first() else {
                    return Ok(None);
                };
                least.push(C::Class(class.clone()));
            }
        }
        Ok(match least.len() {
            0 => None,
            1 => least.pop(),
            _ => Some(C::ObjectIntersectionOf(least.into_iter().collect())),
        })
    }
}

/// One rewrite of an axiom that is not Horn: `up` makes the axiom stronger and else
/// weaker, and `pos` is the polarity of the expression in hand, positive on the right of
/// an inclusion.
struct Rewrite<'t> {
    up: bool,
    pick: usize,
    common: Option<&'t Common<'t>>,
    shun: Option<(&'t Taxonomy, &'t Closure, &'t [u64])>,
    left: usize,
    /// the most disjuncts of a union that a pick chose from
    width: usize,
    /// the choices already made in this bound, used to break phase alignment on later picks
    unions: usize,
}

impl Rewrite<'_> {
    /// Counts how many shunned lower-bound nodes (directly or via `rows.above`) are hit by
    /// named classes in a positive disjunct expression.
    fn shun_score(expr: &C, tax: &Taxonomy, rows: &Closure, bits: &[u64]) -> usize {
        let hit = |m: usize| bits.get(m / 64).is_some_and(|&w| w & (1 << (m % 64)) != 0);
        let class_score = |k: &Class| -> usize {
            let Some(x) = tax.node_of(k) else {
                return 0;
            };
            if x == rows.bottom as usize {
                return usize::MAX / 4;
            }
            usize::from(hit(x)) + rows.above[x].iter().filter(|&&m| hit(m as usize)).count()
        };
        match expr {
            C::Class(k) => class_score(k),
            C::ObjectIntersectionOf(cs) => cs
                .iter()
                .map(|c| Self::shun_score(c, tax, rows, bits))
                .fold(0usize, usize::saturating_add),
            _ => 0,
        }
    }

    /// The disjunct index for a choice of `len` alternatives. The first `len` picks visit
    /// each alternative in order; later picks shift by bits of the choice counter so two
    /// unions with opposite orderings are not locked out of phase.
    fn pick_index(&mut self, len: usize) -> usize {
        let u = self.unions;
        self.unions = self.unions.wrapping_add(1);
        if self.pick < len {
            self.pick
        } else {
            let shift = ((self.pick / len) - 1).min(31);
            (self.pick + (u >> shift)) % len
        }
    }
    /// An expression below `e` when the rewrite wants a smaller one in this position,
    /// which is a positive position of an upper bound or a negative one of a lower
    /// bound, and else an expression above `e`.
    fn expr(&mut self, e: &C, pos: bool) -> Option<C> {
        self.left = self.left.checked_sub(1)?;
        let small = self.up == pos;
        let edge = || if small { nothing() } else { thing() };
        Some(match e {
            C::ObjectIntersectionOf(cs) => C::ObjectIntersectionOf(
                cs.iter()
                    .map(|c| self.expr(c, pos))
                    .collect::<Option<_>>()?,
            ),
            C::ObjectUnionOf(cs) if pos && cs.len() >= 2 => {
                if small {
                    self.width = self.width.max(cs.len());
                    let base = self.pick_index(cs.len());
                    let at = if let Some((tax, rows, bits)) = self.shun {
                        cs.iter()
                            .enumerate()
                            .min_by_key(|(i, c)| {
                                (
                                    Self::shun_score(c, tax, rows, bits),
                                    (*i + cs.len() - base) % cs.len(),
                                )
                            })
                            .map_or(base, |(i, _)| i)
                    } else {
                        base
                    };
                    self.expr(cs.iter().nth(at)?, pos)?
                } else {
                    self.common.and_then(|c| c.of(cs)).unwrap_or_else(thing)
                }
            }
            C::ObjectUnionOf(cs) => C::ObjectUnionOf(
                cs.iter()
                    .map(|c| self.expr(c, pos))
                    .collect::<Option<_>>()?,
            ),
            C::ObjectOneOf(ns) if pos && ns.len() >= 2 => {
                if small {
                    self.width = self.width.max(ns.len());
                    let at = self.pick_index(ns.len());
                    C::ObjectOneOf(ns.iter().nth(at).cloned().into_iter().collect())
                } else {
                    self.common
                        .and_then(|c| c.of_members(ns))
                        .unwrap_or_else(thing)
                }
            }
            C::ObjectComplementOf(c) => {
                if let C::ObjectComplementOf(inner) = c.as_ref() {
                    return self.expr(inner, pos);
                }
                if pos {
                    C::ObjectComplementOf(Box::new(self.expr(c, false)?))
                } else {
                    edge()
                }
            }
            C::ObjectSomeValuesFrom(p, c) => {
                C::ObjectSomeValuesFrom(p.clone(), Box::new(self.expr(c, pos)?))
            }
            C::ObjectAllValuesFrom(p, c) if pos => {
                C::ObjectAllValuesFrom(p.clone(), Box::new(self.expr(c, pos)?))
            }
            C::ObjectAllValuesFrom(..) => edge(),
            C::ObjectMinCardinality(n, p, f) if pos || *n <= 1 => {
                C::ObjectMinCardinality(*n, p.clone(), self.filler(f, pos)?)
            }
            C::ObjectMinCardinality(_, p, f) => {
                if small {
                    nothing()
                } else {
                    let f = self.filler(f, pos)?.map_or_else(thing, |b| *b);
                    C::ObjectSomeValuesFrom(p.clone(), Box::new(f))
                }
            }
            C::ObjectMaxCardinality(n, p, f) if pos && *n <= 1 => {
                C::ObjectMaxCardinality(*n, p.clone(), self.filler(f, false)?)
            }
            C::ObjectMaxCardinality(_, p, f) if pos => {
                if small {
                    C::ObjectMaxCardinality(1, p.clone(), self.filler(f, false)?)
                } else {
                    thing()
                }
            }
            C::ObjectMaxCardinality(..) => edge(),
            C::ObjectExactCardinality(n, p, f) => {
                let least = self.expr(&C::ObjectMinCardinality(*n, p.clone(), f.clone()), pos)?;
                let most = self.expr(&C::ObjectMaxCardinality(*n, p.clone(), f.clone()), pos)?;
                C::ObjectIntersectionOf([least, most].into_iter().collect())
            }
            // An upper bound picks among the values and the operands of a data range as
            // it picks among disjuncts. A lower bound keeps a data restriction as it is,
            // and leaves the axiom out when the restriction is not Horn.
            C::DataSomeValuesFrom(ps, r) if self.up => {
                C::DataSomeValuesFrom(ps.clone(), self.range(r, pos)?)
            }
            C::DataAllValuesFrom(ps, r) if self.up && pos => {
                C::DataAllValuesFrom(ps.clone(), self.range(r, pos)?)
            }
            C::DataAllValuesFrom(..) if self.up => edge(),
            C::DataMinCardinality(n, p, r) if self.up && (pos || *n <= 1) => {
                C::DataMinCardinality(*n, p.clone(), self.data_filler(r, pos)?)
            }
            C::DataMinCardinality(_, p, r) if self.up => {
                let r = self
                    .data_filler(r, pos)?
                    .unwrap_or_else(|| DataRange::Datatype(Datatype::literal()));
                C::DataSomeValuesFrom(vec![p.clone()], r)
            }
            C::DataMaxCardinality(n, p, r) if self.up && pos => {
                C::DataMaxCardinality((*n).min(1), p.clone(), self.data_filler(r, false)?)
            }
            C::DataMaxCardinality(..) if self.up => edge(),
            C::DataExactCardinality(n, p, r) if self.up => {
                let least = self.expr(&C::DataMinCardinality(*n, p.clone(), r.clone()), pos)?;
                let most = self.expr(&C::DataMaxCardinality(*n, p.clone(), r.clone()), pos)?;
                C::ObjectIntersectionOf([least, most].into_iter().collect())
            }
            other => other.clone(),
        })
    }

    /// A data range of an upper bound: below `r` in a positive position, where it keeps
    /// one value of an enumeration and one operand of a union, and above it in a
    /// negative one.
    fn range(&mut self, r: &DataRange, pos: bool) -> Option<DataRange> {
        self.left = self.left.checked_sub(1)?;
        Some(match r {
            DataRange::OneOf(ls) if pos && ls.len() >= 2 => {
                self.width = self.width.max(ls.len());
                let at = self.pick_index(ls.len());
                DataRange::OneOf(ls.iter().nth(at).cloned().into_iter().collect())
            }
            DataRange::UnionOf(rs) if pos && rs.len() >= 2 => {
                self.width = self.width.max(rs.len());
                let at = self.pick_index(rs.len());
                self.range(rs.iter().nth(at)?, pos)?
            }
            DataRange::UnionOf(rs) => DataRange::UnionOf(
                rs.iter()
                    .map(|r| self.range(r, pos))
                    .collect::<Option<_>>()?,
            ),
            DataRange::IntersectionOf(rs) => DataRange::IntersectionOf(
                rs.iter()
                    .map(|r| self.range(r, pos))
                    .collect::<Option<_>>()?,
            ),
            DataRange::ComplementOf(r) if pos => {
                DataRange::ComplementOf(Box::new(self.range(r, false)?))
            }
            DataRange::ComplementOf(_) => DataRange::Datatype(Datatype::literal()),
            other => other.clone(),
        })
    }

    fn data_filler(&mut self, r: &Option<DataRange>, pos: bool) -> Option<Option<DataRange>> {
        match r {
            None => Some(None),
            Some(r) => Some(Some(self.range(r, pos)?)),
        }
    }

    fn filler(&mut self, f: &Option<Box<C>>, pos: bool) -> Option<Option<Box<C>>> {
        match f {
            None => Some(None),
            Some(c) => Some(Some(Box::new(self.expr(c, pos)?))),
        }
    }

    fn sub(&mut self, l: &C, r: &C, out: &mut Vec<K>) -> Option<()> {
        let l = self.expr(l, false)?;
        let r = self.expr(r, true)?;
        if !is(&l, crate::vocab::OWL_NOTHING) && !is(&r, crate::vocab::OWL_THING) {
            out.push(K::SubClassOf(l, r));
        }
        Some(())
    }

    /// The axioms that stand for `ax` in the bound, or `None` for an axiom the rewrite
    /// does not cover or whose expressions pass its bound.
    fn axiom(&mut self, ax: &K, out: &mut Vec<K>) -> Option<()> {
        match ax {
            K::SubClassOf(l, r) => self.sub(l, r, out)?,
            K::EquivalentClasses(cs) => {
                let mut prev = cs.iter().next_back()?;
                for c in cs {
                    self.sub(prev, c, out)?;
                    if cs.len() == 2 {
                        self.sub(c, prev, out)?;
                        break;
                    }
                    prev = c;
                }
            }
            K::DisjointClasses(cs) => {
                let mut kept = Vec::new();
                for c in cs.iter() {
                    let c = self.expr(c, false)?;
                    if !is(&c, crate::vocab::OWL_NOTHING) {
                        kept.push(c);
                    }
                }
                if kept.len() >= 2 {
                    out.push(K::DisjointClasses(kept.into_iter().collect()));
                }
            }
            K::DisjointUnion(a, cs) => {
                let a = C::Class(a.clone());
                let union = C::ObjectUnionOf(cs.iter().cloned().collect());
                self.sub(&a, &union, out)?;
                for c in cs.iter() {
                    self.sub(c, &a, out)?;
                }
                self.axiom(&K::DisjointClasses(cs.clone()), out)?;
            }
            K::ObjectPropertyDomain(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ObjectPropertyDomain(p.clone(), c));
                }
            }
            K::ObjectPropertyRange(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ObjectPropertyRange(p.clone(), c));
                }
            }
            K::DataPropertyDomain(p, c) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::DataPropertyDomain(p.clone(), c));
                }
            }
            K::ClassAssertion(c, i) => {
                let c = self.expr(c, true)?;
                if !is(&c, crate::vocab::OWL_THING) {
                    out.push(K::ClassAssertion(c, i.clone()));
                }
            }
            K::DataPropertyRange(p, r) if self.up => {
                let r = self.range(r, true)?;
                out.push(K::DataPropertyRange(p.clone(), r));
            }
            _ => return None,
        }
        Some(())
    }
}

/// E ≡ ¬F entails a disjoint cover of the domain. The usual upper
/// rewrite forces E everywhere. For simple existentials the opposite
/// choice, F everywhere and E nowhere, is also Horn.
fn existential_cover(ax: &K) -> Option<(&C, &C)> {
    let K::EquivalentClasses(cs) = ax else {
        return None;
    };
    if cs.len() != 2 {
        return None;
    }
    let (e, f) = match (cs.first()?, cs.last()?) {
        (C::ObjectComplementOf(f), e) | (e, C::ObjectComplementOf(f)) => (e, f.as_ref()),
        _ => return None,
    };
    let simple = |c: &C| matches!(c, C::ObjectSomeValuesFrom(_, x) if matches!(&**x, C::Class(_)));
    (simple(e) && simple(f)).then_some((e, f))
}

/// The Horn axioms that stand for `triggers` in one bound, and the most disjuncts a pick
/// chose from. `None` when an upper bound cannot cover an axiom. A lower bound leaves
/// such an axiom out, which only makes it weaker.
fn variant(
    triggers: &[&K],
    up: bool,
    pick: usize,
    common: Option<&Common<'_>>,
    shun: Option<(&Taxonomy, &Closure, &[u64])>,
    s: &Scratch<'_>,
) -> Result<Option<(Vec<K>, usize)>, Error> {
    let mut owned = Vec::new();
    let mut made = Vec::new();
    let mut width = 0;
    let mut unions = 0usize;
    for &ax in triggers {
        if !s.spend_with_poll_interval(1, 32)? {
            return Ok(None);
        }
        if up && let Some((e, f)) = existential_cover(ax) {
            width = width.max(2);
            if pick % 2 == 1 {
                if !s.spend_with_poll_interval(6, 32)? {
                    return Ok(None);
                }
                s.reserve(&mut owned, 2)?;
                s.grow(
                    dl_reduce::ce_retained_bytes(e)
                        .saturating_add(dl_reduce::ce_retained_bytes(f))
                        .saturating_add(crate::vocab::OWL_THING.len())
                        .saturating_add(crate::vocab::OWL_NOTHING.len()),
                )?;
                owned.push(K::SubClassOf(thing(), f.clone()));
                owned.push(K::SubClassOf(e.clone(), nothing()));
                continue;
            }
        }
        let mut rw = Rewrite {
            up,
            pick,
            common,
            shun,
            left: EXPR_NODES,
            width: 0,
            unions,
        };
        made.clear();
        let covered = rw.axiom(ax, &mut made).is_some();
        width = width.max(rw.width);
        unions = rw.unions;
        if let Some(e) = common.and_then(|c| c.stopped.borrow_mut().take()) {
            return Err(e);
        }
        if !s.spend_with_poll_interval(EXPR_NODES - rw.left, 32)? {
            return Ok(None);
        }
        if !covered {
            if up {
                return Ok(None);
            }
            continue;
        }
        for k in made.drain(..) {
            let horn = dl::is_horn_polled(&k, &mut || poll(s.limits))?;
            if !horn {
                if up {
                    return Ok(None);
                }
                continue;
            }
            s.grow(dl_reduce::axiom_retained_heap_bytes(&k))?;
            s.push(&mut owned, k)?;
        }
    }
    #[cfg(test)]
    if up {
        tests::pressure(tests::Stage::Variant, s)?;
    }
    Ok(Some((owned, width)))
}

fn heap(owned: &[K]) -> usize {
    owned
        .iter()
        .map(dl_reduce::axiom_retained_heap_bytes)
        .sum::<usize>()
}

/// Bytes given back to the meter when their owner drops.
struct Held<'m> {
    meter: &'m Meter<'m>,
    bytes: usize,
}

impl<'m> Held<'m> {
    fn new(meter: &'m Meter<'m>) -> Self {
        Self { meter, bytes: 0 }
    }

    fn from_bytes(meter: &'m Meter<'m>, bytes: usize) -> Self {
        Self { meter, bytes }
    }

    fn grow(&mut self, bytes: usize, s: &Scratch<'_>) -> Result<(), Error> {
        s.grow(bytes)?;
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(())
    }

    /// Pass the grant with a moved allocation. Only a new backing vector
    /// needs admission when the payload itself stays put.
    fn transfer(&mut self, bytes: usize, to: &mut usize) {
        self.bytes -= bytes;
        *to += bytes;
    }

    fn release(&mut self, bytes: usize) {
        self.bytes -= bytes;
        self.meter.free(bytes);
    }

    fn map_entry<'a, K: Eq + std::hash::Hash, V: Default>(
        &mut self,
        map: &'a mut FxHashMap<K, V>,
        key: K,
        s: &Scratch<'_>,
    ) -> Result<&'a mut V, Error> {
        let before = self.meter.mark();
        let entry = s.hash_map_entry(map, key);
        self.bytes = self
            .bytes
            .saturating_add(self.meter.mark().saturating_sub(before));
        entry
    }

    fn insert_set<T: Eq + std::hash::Hash>(
        &mut self,
        set: &mut FxHashSet<T>,
        value: T,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        let before = self.meter.mark();
        let result = s.hash_set_insert(set, value);
        self.bytes += self.meter.mark() - before;
        result
    }

    fn push_vec<T>(&mut self, v: &mut Vec<T>, x: T, s: &Scratch<'_>) -> Result<(), Error> {
        let old = vec_bytes(v);
        s.push(v, x)?;
        let new = vec_bytes(v);
        self.bytes = self.bytes.saturating_add(new.saturating_sub(old));
        Ok(())
    }

    fn reserve_vec<T>(
        &mut self,
        v: &mut Vec<T>,
        additional: usize,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        let old = vec_bytes(v);
        s.reserve(v, additional)?;
        let new = vec_bytes(v);
        self.bytes = self.bytes.saturating_add(new.saturating_sub(old));
        Ok(())
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.meter.free(self.bytes);
    }
}

/// The fewest names of a taxonomy that a pass over the axioms keeps a table of.
const NAMES: usize = 1024;

/// The nodes of a taxonomy's classes by name, for a pass that asks for the node of a
/// class of every axiom. A long taxonomy answers from a table of its names while the
/// meter admits one, and the table's bytes are returned when the value drops. Without
/// the table the answers come from [`Taxonomy::node_of`], which they equal.
struct NodeNames<'t, 'm> {
    tax: &'t Taxonomy,
    table: Option<(super::taxonomy::NameIndex, Held<'m>)>,
}

impl<'t, 'm> NodeNames<'t, 'm> {
    fn new(tax: &'t Taxonomy, s: &Scratch<'m>) -> Result<Self, Error> {
        let mut table = None;
        if tax.lookup_entries().len() >= NAMES
            && let Some(bytes) = super::taxonomy::NameIndex::bytes(tax)
            && s.meter.grow(bytes)
        {
            let held = Held::from_bytes(s.meter, bytes);
            table = super::taxonomy::NameIndex::build(tax, &mut || poll(s.limits))?
                .map(|index| (index, held));
        }
        Ok(Self { tax, table })
    }

    fn node_of(&self, k: &Class) -> Option<usize> {
        match &self.table {
            Some((index, _)) => index.node_of(self.tax, k),
            None => self.tax.node_of(k),
        }
    }
}

/// Owned axioms whose retained heap bytes and backing vector capacity stay charged to
/// `meter` until dropped or transferred.
struct MeteredAxioms<'m> {
    meter: &'m Meter<'m>,
    axioms: Vec<K>,
    heap: usize,
}

impl<'m> MeteredAxioms<'m> {
    fn new(meter: &'m Meter<'m>) -> Self {
        Self {
            meter,
            axioms: Vec::new(),
            heap: 0,
        }
    }

    fn with_capacity(cap: usize, s: &Scratch<'m>) -> Result<Self, Error> {
        let mut axioms = Vec::new();
        s.reserve(&mut axioms, cap)?;
        Ok(Self {
            meter: s.meter,
            axioms,
            heap: 0,
        })
    }

    fn push(&mut self, k: K, s: &Scratch<'_>) -> Result<(), Error> {
        let h = dl_reduce::axiom_retained_heap_bytes(&k);
        s.grow(h)?;
        if let Err(e) = s.push(&mut self.axioms, k) {
            self.meter.free(h);
            return Err(e);
        }
        self.heap = self.heap.saturating_add(h);
        Ok(())
    }

    fn as_slice(&self) -> &[K] {
        &self.axioms
    }

    fn len(&self) -> usize {
        self.axioms.len()
    }

    fn sort_and_dedup(&mut self, limits: &Limits) -> Result<(), Error> {
        sort(&mut self.axioms, limits)?;
        self.axioms.dedup();
        let kept = heap(&self.axioms);
        let freed = self.heap.saturating_sub(kept);
        self.meter.free(freed);
        self.heap = kept;
        Ok(())
    }

    fn transfer_into(mut self, dst: &mut Vec<K>, s: &Scratch<'_>) -> Result<(), Error> {
        for k in self.axioms.drain(..) {
            let h = dl_reduce::axiom_retained_heap_bytes(&k);
            s.push(dst, k)?;
            self.heap = self.heap.saturating_sub(h);
        }
        Ok(())
    }
}

impl Drop for MeteredAxioms<'_> {
    fn drop(&mut self) {
        self.meter
            .free(self.heap.saturating_add(vec_bytes(&self.axioms)));
    }
}

/// Shared retry context for independent preparation steps. Each step
/// publishes its output only on success, so its scratch can be discarded.
struct LowerRetry<'a, 'm> {
    released: &'a Cell<usize>,
    scratch: &'a Scratch<'m>,
}

impl LowerRetry<'_, '_> {
    fn prepare<T>(
        &self,
        saved: &mut Option<(Live<'_>, Stats, usize)>,
        run: impl FnMut() -> Result<T, Error>,
    ) -> Result<T, Error> {
        retry_without_lower(saved, self.released, self.scratch, |_| false, run)
    }
}

/// The saturation of a bound's complete run. The run admitted its state against the
/// memory limit, and the meter holds that state for as long as the saturation lives, so
/// that what the call reads and builds beside it is admitted beside it.
struct Live<'m> {
    sat: Saturation,
    held: Held<'m>,
}

impl Live<'_> {
    /// Field drop order releases the residual saturation before its charge.
    fn retire(mut self, limits: &Limits) {
        saturate::retire_contexts(&mut self.sat, limits);
    }
}

fn retire_lower(saved: Option<(Live<'_>, Stats, usize)>, limits: &Limits) {
    if let Some((low, _, _)) = saved {
        low.retire(limits);
    }
}

/// A retained graph is optional. On refusal discard only the failed
/// attempt's scratch and the graph. Work already spent and the session's
/// paid high water survive the retry. The caller must not publish a
/// partial result or release pre-existing buffers inside the attempt.
fn retry_without_lower<T>(
    saved: &mut Option<(Live<'_>, Stats, usize)>,
    released: &Cell<usize>,
    s: &Scratch<'_>,
    refused: impl FnOnce(&T) -> bool,
    mut run: impl FnMut() -> Result<T, Error>,
) -> Result<T, Error> {
    let mark = s.meter.mark();
    let result = run();
    if saved.is_some()
        && match &result {
            Err(Error::Memory { .. }) => true,
            Ok(value) => refused(value),
            _ => false,
        }
    {
        drop(result);
        s.meter.settle(mark, 0, 0);
        let (low, _, _) = saved.take().unwrap();
        released.set(low.held.bytes);
        low.retire(s.limits);
        poll(s.limits)?;
        return run();
    }
    result
}

/// A complete run of a bound: its saturation, whether it is consistent, its taxonomy and
/// statistics, and the bytes that were live beside it. The meter does not hold the
/// taxonomy, which the caller admits when it keeps it.
type Ran<'m> = (Live<'m>, bool, Taxonomy, Stats, usize);

/// Outcome of one complete component run, distinguishing a memory refusal from a
/// logical/budget decline so upper-bound loops stop retrying identical OOM builds.
#[allow(clippy::large_enum_variant)]
enum ComponentOutcome {
    Done(Saturation, bool, Taxonomy, Stats),
    Declined(Vec<super::Excluded>),
    Memory,
}

#[allow(clippy::large_enum_variant)]
enum ComponentSatOutcome {
    Done(Saturation, bool, Stats),
    Declined,
    Memory,
}

#[allow(clippy::large_enum_variant)]
enum RunOutcome<'m> {
    Done(Ran<'m>),
    Declined(Vec<super::Excluded>),
    Memory,
}

#[allow(clippy::large_enum_variant)]
enum RunSatOutcome<'m> {
    Done(Live<'m>, bool),
    Declined,
    Memory,
}

fn with_released_lower<T>(
    session: &Session<'_>,
    released: usize,
    horn: bool,
    run: impl FnOnce(&Session<'_>) -> T,
) -> T {
    let limits = session.limits;
    if horn && released > super::HORN_MEMORY_CEILING && limits.horn_memory.is_none() {
        // The first completed lower bound can release the same space
        // as a completed Horn fallback. Only reuse its dropped state,
        // never the live taxonomy or a speculative high-water mark.
        let bounded = Limits {
            horn_memory: super::bounds_horn_memory(
                None,
                released,
                limits.max_memory.unwrap_or(usize::MAX),
            ),
            ..limits.clone()
        };
        let larger = Session {
            limits: &bounded,
            admitted: session.admitted,
            held: session.held,
            peak: session.peak.clone(),
            defer: session.defer.clone(),
        };
        let answer = run(&larger);
        session.peak.set(larger.peak.get());
        session.defer.set(larger.defer.get());
        answer
    } else {
        run(session)
    }
}

/// The Thing probe is always read to check the bound's consistency.
pub(super) fn split_source(sources: &[&K], name: &str) -> bool {
    let source = match name.strip_prefix(guarded::OURS) {
        Some("p0") => return true,
        Some(probe) => match probe.strip_prefix("c:") {
            Some(c) => c,
            None => return false,
        },
        None => name,
    };
    sources
        .binary_search_by(|k| {
            let K::Declaration(Entity::Class(c)) = k else {
                unreachable!()
            };
            c.as_str().cmp(source)
        })
        .is_ok()
}

fn started(sat: &Saturation, e: u32) -> bool {
    sat.ctx
        .get(e as usize)
        .and_then(OnceLock::get)
        .is_some_and(|c| c.started.load(Ordering::Relaxed))
}

/// The fold follows named subsumers of Thing through their own rows.
/// If a pick introduces a new one, retry with all roots before folding.
/// Bound the check itself and use the same fallback for a wide top.
fn split_top_ready(sat: &Saturation, limits: &Limits) -> Result<bool, Error> {
    let mut scan = TerminologyScan { limits, steps: 0 };
    let mut top = [index::TOP; 64];
    let mut len = 1;
    let mut next = 0;
    while next < len {
        let u = top[next];
        next += 1;
        if !started(sat, u) {
            return Ok(false);
        }
        let mut wide = false;
        sat.visit_satisfiable_named_subsumers(
            u,
            || scan.step(),
            |e| {
                if !top[..len].contains(&e) {
                    if len < top.len() {
                        top[len] = e;
                        len += 1;
                    } else {
                        wide = true;
                    }
                }
                Ok(())
            },
        )?;
        if wide {
            return Ok(false);
        }
    }
    Ok(true)
}

fn component_sat_outcome(
    session: &Session<'_>,
    rows: &[&K],
    beside: usize,
    split_sources: usize,
    counting: bool,
    seed: Option<std::sync::Arc<index::horn_base::Base>>,
    runs: &mut usize,
) -> Result<ComponentSatOutcome, Error> {
    *runs += 1;
    let mut sat = Saturation::new();
    sat.horn_base = seed.map(|prefix| (rows.as_ptr() as usize, prefix));
    sat.split_sources = split_sources;
    sat.no_counting = !counting;
    let answer = session.exact_without_taxonomy(&mut sat, rows, beside, true);
    sat.horn_base = None;
    sat.split_sources = 0;
    sat.no_counting = false;
    if !matches!(answer, Ok(Some(_))) {
        saturate::retire_contexts(&mut sat, session.limits);
    }
    match answer {
        Ok(Some((ok, stats))) => Ok(ComponentSatOutcome::Done(sat, ok, stats)),
        Ok(None) => Ok(ComponentSatOutcome::Declined),
        Err(Error::Memory { .. }) => Ok(ComponentSatOutcome::Memory),
        Err(e) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn component_outcome(
    lower: bool,
    session: &Session<'_>,
    rows: &[&K],
    beside: usize,
    horn: bool,
    counting: bool,
    seed: Option<std::sync::Arc<index::horn_base::Base>>,
    runs: &mut usize,
) -> Result<ComponentOutcome, Error> {
    *runs += 1;
    let mut sat = Saturation::new();
    sat.horn_lower = lower;
    sat.horn_base = seed.map(|prefix| (rows.as_ptr() as usize, prefix));
    // the run of Tier D on a module is the certificate's last step, with no fallback
    sat.settling = !horn;
    sat.no_counting = !counting;
    let answer = session.exact(&mut sat, rows, None, beside, horn);
    // the switches are this run's, and the saturation can become the caller's, whose next
    // run counts and budgets normally again
    sat.horn_base = None;
    sat.settling = false;
    sat.no_counting = false;
    if !matches!(answer, Ok(Some(_))) {
        saturate::retire_contexts(&mut sat, session.limits);
    }
    match answer {
        Ok(Some((ok, tax, stats))) => Ok(ComponentOutcome::Done(sat, ok, tax, stats)),
        Ok(None) => Ok(ComponentOutcome::Declined(std::mem::take(
            &mut sat.excluded,
        ))),
        Err(Error::Memory { .. }) => Ok(ComponentOutcome::Memory),
        Err(e) => Err(e),
    }
}

/// Where a guarded round stopped early for the batched settlement: the kind of the
/// round, the next pick, the picks its width allows, the first consistent pick, the
/// rejections in a row, and whether the picks had ended for another reason.
struct Handed {
    elect_mode: u8,
    assign: bool,
    pick: usize,
    picks: usize,
    base_pick: Option<usize>,
    consec_rejected: usize,
    picks_done: bool,
}

/// One complete run of a component in a saturation of its own. A run that leaves an
/// axiom out, passes a bound or is refused memory gives no answer. Without `counting`
/// the run of Tier D leaves out the axioms that need counting, as the fallback of a run
/// that passed its counting bound does.
fn component(
    session: &Session<'_>,
    rows: &[&K],
    beside: usize,
    horn: bool,
    counting: bool,
    runs: &mut usize,
) -> Result<Option<(Saturation, bool, Taxonomy, Stats)>, Error> {
    match component_outcome(false, session, rows, beside, horn, counting, None, runs)? {
        ComponentOutcome::Done(sat, ok, tax, stats) => Ok(Some((sat, ok, tax, stats))),
        ComponentOutcome::Declined(_) | ComponentOutcome::Memory => Ok(None),
    }
}

/// Memoizes normalized (sorted, deduplicated) upper-bound rewrite payloads within one
/// phase so duplicate picks never pay for a redundant Horn saturation run.
struct SeenUppers<'m, T = ()> {
    meter: &'m Meter<'m>,
    buckets: FxHashMap<u64, Vec<(Vec<K>, T)>>,
    entries: usize,
    bytes: usize,
}

enum UpperEntry<'a, T> {
    New(Option<&'a mut T>),
    Duplicate(T),
}

impl SeenUppers<'_> {
    fn insert_if_new(&mut self, axioms: &[K], s: &Scratch<'_>) -> Result<bool, Error> {
        Ok(matches!(self.entry(axioms, s)?, UpperEntry::New(_)))
    }
}

impl<'m, T: Copy + Default> SeenUppers<'m, T> {
    const MAX_ENTRIES: usize = 64;
    const MAX_BYTES: usize = 8 * 1024 * 1024;

    fn new(meter: &'m Meter<'m>) -> Self {
        Self {
            meter,
            buckets: FxHashMap::default(),
            entries: 0,
            bytes: 0,
        }
    }

    /// Retain the outcome alongside the normalized rewrite when the budget allows.
    /// An uncached rewrite runs normally without an outcome slot.
    fn entry(&mut self, axioms: &[K], s: &Scratch<'_>) -> Result<UpperEntry<'_, T>, Error> {
        struct SeenPoll<'a>(&'a Limits);
        impl ScratchBudget for SeenPoll<'_> {
            const POLL_EVERY: usize = 32;
            fn poll(&self) -> Result<(), Error> {
                poll(self.0)
            }
            fn grow(&mut self, _: usize) -> Result<(), Error> {
                unreachable!("SeenUppers structural hashing/equality allocates no scratch")
            }
            fn release(&mut self, _: usize) {
                unreachable!("SeenUppers structural hashing/equality allocates no scratch")
            }
            fn overflow(&self) -> Error {
                unreachable!("SeenUppers structural hashing/equality allocates no scratch")
            }
        }

        poll(s.limits)?;
        // A list too long to record is longer than every recorded one, so it is new, and
        // neither its hash nor its bytes are read.
        if axioms.len().saturating_mul(size_of::<K>()) > Self::MAX_BYTES {
            return Ok(UpperEntry::New(None));
        }
        let budget = SeenPoll(s.limits);
        let mut h = FxHasher::default();
        let mut steps = 0usize;
        axioms.len().hash(&mut h);
        for ax in axioms {
            polled::PolledKey::hash_polled(ax, &mut h, &mut steps, &budget)?;
        }
        let key = h.finish();
        if let Some(list) = self.buckets.get(&key) {
            for (prev, outcome) in list {
                steps = steps.saturating_add(1);
                if steps.is_multiple_of(32) {
                    poll(s.limits)?;
                }
                if prev.len() == axioms.len() {
                    let mut equal = true;
                    for (a, b) in prev.iter().zip(axioms.iter()) {
                        if !polled::PolledKey::eq_polled(a, b, &mut steps, &budget)? {
                            equal = false;
                            break;
                        }
                    }
                    if equal {
                        return Ok(UpperEntry::Duplicate(*outcome));
                    }
                }
            }
        }
        let mut heap_bytes = 0usize;
        let mut tick_bytes = |n: usize| -> Result<(), Error> {
            let prev = steps;
            steps = steps.saturating_add(n);
            if prev / 32 != steps / 32 {
                poll(s.limits)?;
            }
            Ok(())
        };
        for ax in axioms {
            heap_bytes = heap_bytes.saturating_add(dl_reduce::axiom_retained_heap_bytes_poll(
                ax,
                &mut tick_bytes,
            )?);
        }
        let add_bytes = axioms
            .len()
            .saturating_mul(size_of::<K>())
            .saturating_add(heap_bytes)
            .saturating_add(size_of::<(Vec<K>, T)>() + 32);
        if self.entries < Self::MAX_ENTRIES
            && self.bytes.saturating_add(add_bytes) <= Self::MAX_BYTES
            && s.meter.grow(add_bytes)
        {
            let bucket = self.buckets.entry(key).or_default();
            bucket.push((axioms.to_vec(), T::default()));
            self.entries += 1;
            self.bytes = self.bytes.saturating_add(add_bytes);
            return Ok(UpperEntry::New(bucket.last_mut().map(|(_, value)| value)));
        }
        Ok(UpperEntry::New(None))
    }
}

impl<T> Drop for SeenUppers<'_, T> {
    fn drop(&mut self) {
        self.buckets.clear();
        self.meter.free(self.bytes);
        self.bytes = 0;
    }
}

/// Checks whether a data range is syntactically well-formed (no ill-typed literals, no
/// invalid facet restrictions, and bounded size) so an interpretation can always extend to
/// a singly-defined unused datatype with this definition.
fn range_well_formed(
    r: &DataRange,
    left: &mut usize,
    steps: &mut usize,
    limits: &Limits,
) -> Result<bool, Error> {
    *steps = steps.saturating_add(1);
    if (*steps).is_multiple_of(32) {
        poll(limits)?;
    }
    let Some(next) = left.checked_sub(1) else {
        return Ok(false);
    };
    *left = next;
    match r {
        DataRange::Datatype(_) => Ok(true),
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
            for r in rs {
                if !range_well_formed(r, left, steps, limits)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        DataRange::ComplementOf(r) => range_well_formed(r, left, steps, limits),
        DataRange::OneOf(ls) => {
            for l in ls {
                *steps = steps.saturating_add(1);
                if (*steps).is_multiple_of(32) {
                    poll(limits)?;
                }
                if crate::datatypes::lexical(l.datatype(), l.value()) == Some(false) {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        DataRange::DatatypeRestriction(dt, fs) => {
            for f in fs {
                *steps = steps.saturating_add(1);
                if (*steps).is_multiple_of(32) {
                    poll(limits)?;
                }
                if crate::datatypes::lexical(f.value.datatype(), f.value.value()) == Some(false)
                    || crate::datatypes::facet_problem(dt.as_str(), f.facet.as_str(), &f.value)
                        .is_some()
                {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

fn visit_dr_datatypes_polled<'a>(
    r: &'a DataRange,
    steps: &mut usize,
    limits: &Limits,
    f: &mut impl FnMut(&'a str) -> Result<(), Error>,
) -> Result<(), Error> {
    if (*steps).is_multiple_of(32) {
        poll(limits)?;
    }
    *steps = steps.saturating_add(1);
    match r {
        DataRange::Datatype(d) => f(d.as_str())?,
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
            for r in rs {
                visit_dr_datatypes_polled(r, steps, limits, f)?;
            }
        }
        DataRange::ComplementOf(r) => visit_dr_datatypes_polled(r, steps, limits, f)?,
        DataRange::OneOf(ls) => {
            for l in ls {
                if (*steps).is_multiple_of(32) {
                    poll(limits)?;
                }
                *steps = steps.saturating_add(1);
                f(l.datatype())?;
            }
        }
        DataRange::DatatypeRestriction(d, fs) => {
            f(d.as_str())?;
            for fr in fs {
                if (*steps).is_multiple_of(32) {
                    poll(limits)?;
                }
                *steps = steps.saturating_add(1);
                f(fr.value.datatype())?;
            }
        }
    }
    Ok(())
}

/// Identifies row indices of `DatatypeDefinition(dt, range)` axioms whose defined datatype
/// `dt` is non-builtin, singly defined, has a well-formed `range`, and is never referenced
/// anywhere else in any logical axiom (excluding declarations and its own LHS), including
/// as a literal datatype. Every model of `O \ eliminated` extends to a model of `O` by
/// setting `dt^I = range^I`, preserving all entailments not mentioning `dt`.
fn unused_datatype_definitions(rows: &[&K], s: &Scratch<'_>) -> Result<FxHashSet<usize>, Error> {
    let mark = s.meter.mark();
    let res = (|| -> Result<FxHashSet<usize>, Error> {
        let mut defs: Vec<(usize, &str, &DataRange)> = Vec::new();
        let mut def_counts: FxHashMap<&str, usize> = FxHashMap::default();
        for (i, &ax) in rows.iter().enumerate() {
            if i.is_multiple_of(32) {
                poll(s.limits)?;
            }
            if let K::DatatypeDefinition(dt, range) = ax {
                s.push(&mut defs, (i, dt.as_str(), range))?;
                *s.hash_map_entry(&mut def_counts, dt.as_str())? += 1;
            }
        }
        if defs.is_empty() {
            return Ok(FxHashSet::default());
        }
        let mut used_elsewhere: FxHashSet<&str> = FxHashSet::default();
        let mut mark_used = |iri: &str| -> Result<(), Error> {
            if let Some((&def_iri, _)) = def_counts.get_key_value(iri) {
                s.hash_set_insert(&mut used_elsewhere, def_iri)?;
            }
            Ok(())
        };
        let mut entity_steps = 0usize;
        for (i, &ax) in rows.iter().enumerate() {
            if i.is_multiple_of(32) {
                poll(s.limits)?;
            }
            if !logical(ax) || matches!(ax, K::Declaration(_) | K::DatatypeDefinition(..)) {
                continue;
            }
            visit_axiom_entities(ax, &mut |e| {
                entity_steps = entity_steps.saturating_add(1);
                if entity_steps.is_multiple_of(32) {
                    poll(s.limits)?;
                }
                if let EntityRef::Datatype(d) = e {
                    mark_used(d)?;
                }
                Ok::<(), Error>(())
            })?;
        }
        let mut eliminated: Vec<bool> = Vec::new();
        s.reserve(&mut eliminated, defs.len())?;
        eliminated.resize(defs.len(), false);
        let mut well_formed: Vec<bool> = Vec::new();
        s.reserve(&mut well_formed, defs.len())?;
        well_formed.resize(defs.len(), false);
        let mut wf_steps = 0usize;
        for (idx, &(_, dt, range)) in defs.iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            let mut left = EXPR_NODES;
            well_formed[idx] = !crate::vocab::is_builtin_datatype(dt)
                && def_counts.get(dt).copied().unwrap_or(0) == 1
                && !used_elsewhere.contains(dt)
                && range_well_formed(range, &mut left, &mut wf_steps, s.limits)?;
        }
        // Fixpoint: a definition whose RHS references another defined datatype keeps that
        // datatype live until the referencing definition is itself eliminated.
        let mut rhs_used: FxHashSet<&str> = FxHashSet::default();
        let mut dr_steps = 0usize;
        loop {
            poll(s.limits)?;
            rhs_used.clear();
            for (idx, &(_, _, range)) in defs.iter().enumerate() {
                if idx.is_multiple_of(32) {
                    poll(s.limits)?;
                }
                if !eliminated[idx] {
                    visit_dr_datatypes_polled(range, &mut dr_steps, s.limits, &mut |d| {
                        if def_counts.contains_key(d) {
                            s.hash_set_insert(&mut rhs_used, d)?;
                        }
                        Ok(())
                    })?;
                }
            }
            let mut changed = false;
            for (idx, &(_, dt, _)) in defs.iter().enumerate() {
                if idx.is_multiple_of(32) {
                    poll(s.limits)?;
                }
                if !eliminated[idx] && well_formed[idx] && !rhs_used.contains(dt) {
                    eliminated[idx] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut out = FxHashSet::default();
        for (idx, &(row_idx, _, _)) in defs.iter().enumerate() {
            if idx.is_multiple_of(32) {
                poll(s.limits)?;
            }
            if eliminated[idx] {
                s.hash_set_insert(&mut out, row_idx)?;
            }
        }
        Ok(out)
    })();
    let kept = res.as_ref().map_or(0, |set| {
        if set.is_empty() {
            0
        } else {
            crate::classify::hash_table_size(set.len(), size_of::<usize>())
        }
    });
    s.meter.settle(mark, 0, kept);
    res
}

/// Identifies row indices of `DataPropertyRange(p, DataOneOf(lits))` (`lits.len() >= 2`,
/// all literals well-typed) that are conservatively eliminable: `p` is singly enumerated,
/// non-builtin, has no property hierarchy/disjointness/key axioms, and every other logical
/// occurrence of `p` is downward-monotone (`FunctionalDataProperty`, `DataPropertyRange`,
/// `DataPropertyDomain`, `NegativeDataPropertyAssertion`, positive `DataAllValuesFrom` /
/// `DataMaxCardinality`) or exact on `lits` (`DataHasValue(p, lit)` / `DataPropertyAssertion(p, _, lit)`
/// with `lit ∈ lits`). Every model `M` of `O \ eliminated` extends to a model `M'` of `O`
/// by setting `p^{M'} = p^M ∩ (Δ × lits^M)`, preserving all class and individual entailments.
fn eliminable_data_oneof_ranges(rows: &[&K], s: &Scratch<'_>) -> Result<FxHashSet<usize>, Error> {
    let mark = s.meter.mark();
    let res = (|| -> Result<FxHashSet<usize>, Error> {
        let mut cands: FxHashMap<&str, (usize, &BTreeSet<Literal>, bool)> = FxHashMap::default();
        let mut dup: FxHashSet<&str> = FxHashSet::default();
        for (i, &ax) in rows.iter().enumerate() {
            if i.is_multiple_of(RANGE_POLL_STEP) {
                poll(s.limits)?;
            }
            if let K::DataPropertyRange(p, DataRange::OneOf(lits)) = ax
                && lits.len() >= 2
                && !matches!(
                    p.as_str(),
                    crate::vocab::OWL_TOP_DATA_PROPERTY | crate::vocab::OWL_BOTTOM_DATA_PROPERTY
                )
            {
                let well_typed = lits
                    .iter()
                    .all(|l| crate::datatypes::lexical(l.datatype(), l.value()) != Some(false));
                if !well_typed || cands.contains_key(p.as_str()) {
                    dup.insert(p.as_str());
                } else {
                    s.grow(size_of::<(&str, usize, usize, bool)>() * 2)?;
                    cands.insert(p.as_str(), (i, lits, true));
                }
            }
        }
        for p in dup {
            if let Some(entry) = cands.get_mut(p) {
                entry.2 = false;
            }
        }
        if cands.values().all(|&(_, _, ok)| !ok) {
            return Ok(FxHashSet::default());
        }
        fn check_ce(
            e: &C,
            pos: bool,
            left: &mut usize,
            cands: &mut FxHashMap<&str, (usize, &BTreeSet<Literal>, bool)>,
        ) -> bool {
            let Some(next) = left.checked_sub(1) else {
                return false;
            };
            *left = next;
            match e {
                C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                    cs.iter().all(|c| check_ce(c, pos, left, cands))
                }
                C::ObjectComplementOf(c) => check_ce(c, !pos, left, cands),
                C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
                    check_ce(f, pos, left, cands)
                }
                C::ObjectMinCardinality(_, _, Some(f)) => check_ce(f, pos, left, cands),
                C::ObjectMaxCardinality(_, _, Some(f)) => check_ce(f, !pos, left, cands),
                C::ObjectExactCardinality(_, _, Some(f)) => {
                    check_ce(f, true, left, cands) && check_ce(f, false, left, cands)
                }
                C::DataHasValue(p, lit) => {
                    if let Some((_, lits, ok)) = cands.get_mut(p.as_str())
                        && !lits.contains(lit)
                    {
                        *ok = false;
                    }
                    true
                }
                C::DataAllValuesFrom(ps, _) => {
                    if !pos {
                        for p in ps {
                            if let Some((_, _, ok)) = cands.get_mut(p.as_str()) {
                                *ok = false;
                            }
                        }
                    }
                    true
                }
                C::DataMaxCardinality(_, p, _) => {
                    if !pos && let Some((_, _, ok)) = cands.get_mut(p.as_str()) {
                        *ok = false;
                    }
                    true
                }
                C::DataSomeValuesFrom(ps, _) => {
                    for p in ps {
                        if let Some((_, _, ok)) = cands.get_mut(p.as_str()) {
                            *ok = false;
                        }
                    }
                    true
                }
                C::DataMinCardinality(_, p, _) | C::DataExactCardinality(_, p, _) => {
                    if let Some((_, _, ok)) = cands.get_mut(p.as_str()) {
                        *ok = false;
                    }
                    true
                }
                _ => true,
            }
        }
        for (i, &ax) in rows.iter().enumerate() {
            if i.is_multiple_of(RANGE_POLL_STEP) {
                poll(s.limits)?;
            }
            if !logical(ax) || matches!(ax, K::Declaration(_)) {
                continue;
            }
            match ax {
                K::FunctionalDataProperty(_)
                | K::DataPropertyRange(_, _)
                | K::NegativeDataPropertyAssertion(..) => {}
                K::DataPropertyAssertion(p, _, lit) => {
                    if let Some((_, lits, ok)) = cands.get_mut(p.as_str())
                        && !lits.contains(lit)
                    {
                        *ok = false;
                    }
                }
                K::SubDataPropertyOf(a, b) => {
                    for p in [a, b] {
                        if let Some((_, _, ok)) = cands.get_mut(p.as_str()) {
                            *ok = false;
                        }
                    }
                }
                K::EquivalentDataProperties(ps) => {
                    for p in ps.iter() {
                        if let Some((_, _, ok)) = cands.get_mut(p.as_str()) {
                            *ok = false;
                        }
                    }
                }
                K::DisjointDataProperties(ps) => {
                    for p in ps.iter() {
                        if let Some((_, _, ok)) = cands.get_mut(p.as_str()) {
                            *ok = false;
                        }
                    }
                }
                K::HasKey(c, _, dps) => {
                    for p in dps.iter() {
                        if let Some((_, _, ok)) = cands.get_mut(p.as_str()) {
                            *ok = false;
                        }
                    }
                    let mut left = EXPR_NODES;
                    if !check_ce(c, false, &mut left, &mut cands) {
                        return Ok(FxHashSet::default());
                    }
                }
                K::SubClassOf(l, r) => {
                    let mut left = EXPR_NODES;
                    if !check_ce(l, false, &mut left, &mut cands)
                        || !check_ce(r, true, &mut left, &mut cands)
                    {
                        return Ok(FxHashSet::default());
                    }
                }
                K::EquivalentClasses(cs) => {
                    let mut left = EXPR_NODES;
                    for c in cs {
                        if !check_ce(c, true, &mut left, &mut cands)
                            || !check_ce(c, false, &mut left, &mut cands)
                        {
                            return Ok(FxHashSet::default());
                        }
                    }
                }
                K::DisjointClasses(cs) => {
                    let mut left = EXPR_NODES;
                    for c in cs.iter() {
                        if !check_ce(c, false, &mut left, &mut cands) {
                            return Ok(FxHashSet::default());
                        }
                    }
                }
                K::DisjointUnion(_, cs) => {
                    let mut left = EXPR_NODES;
                    for c in cs.iter() {
                        if !check_ce(c, true, &mut left, &mut cands)
                            || !check_ce(c, false, &mut left, &mut cands)
                        {
                            return Ok(FxHashSet::default());
                        }
                    }
                }
                K::ObjectPropertyDomain(_, c)
                | K::ObjectPropertyRange(_, c)
                | K::DataPropertyDomain(_, c)
                | K::ClassAssertion(c, _) => {
                    let mut left = EXPR_NODES;
                    if !check_ce(c, true, &mut left, &mut cands) {
                        return Ok(FxHashSet::default());
                    }
                }
                _ => {
                    let _ = visit_axiom_entities(ax, &mut |e| {
                        if let EntityRef::DataProperty(p) = e
                            && let Some((_, _, ok)) = cands.get_mut(p.as_str())
                        {
                            *ok = false;
                        }
                        Ok::<(), Error>(())
                    });
                }
            }
        }
        let mut out = FxHashSet::default();
        for &(row_idx, _, ok) in cands.values() {
            if ok {
                out.insert(row_idx);
            }
        }
        Ok(out)
    })();
    let kept = res.as_ref().map_or(0, |set| {
        if set.is_empty() {
            0
        } else {
            crate::classify::hash_table_size(set.len(), size_of::<usize>())
        }
    });
    s.meter.settle(mark, 0, kept);
    res
}

/// The named types of a run as pairs of an individual and a node of `tax`, sorted. With
/// `plain` the classes that a guarded bound makes up are left out. `None` for a run that
/// names an individual or a class the call does not hold, and past the work bound.
fn types(
    sat: &Saturation,
    tax: &Taxonomy,
    names: &[&NamedIndividual],
    plain: bool,
    s: &Scratch<'_>,
) -> Result<Option<Vec<u64>>, Error> {
    if sat.dirty
        || !sat.consistent
        || names.len() >= u32::MAX as usize
        || tax.nodes().len() >= (u32::MAX - 1) as usize
    {
        return Ok(None);
    }
    if sat.split_answer.is_none() {
        if sat.index.is_none() {
            return Ok(None);
        }
        return types_fast(sat, tax, names, plain, s);
    }
    let mut pairs = Vec::new();
    let mut failed: Option<Error> = None;
    // a name that the bound's taxonomy or the call does not hold, or the call's work bound
    let mut declined = false;
    let visited = sat.visit_realization(&mut |ind, classes| {
        let Ok(i) = names.binary_search_by(|n| n.as_str().cmp(ind)) else {
            declined = true;
            return false;
        };
        for (at, c) in classes.enumerate() {
            // the classes that a guarded bound makes up are not the ontology's
            if plain && guarded::ours(c) {
                if at % RANGE_POLL_STEP == RANGE_POLL_STEP - 1
                    && let Err(e) = poll(s.limits)
                {
                    failed = Some(e);
                    return false;
                }
                continue;
            }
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

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WalkPhase {
    MixedUnion,
    Isolation,
    SubLeaves,
    SupLeaves,
    ReverseWorld,
    Bottom,
    Top,
    Ownership,
    Commit,
}

#[cfg(test)]
thread_local! {
    static WALK_PHASE: Cell<Option<WalkPhase>> = const { Cell::new(None) };
}

/// The transient query closure for a component belongs to the classification
/// budget. Never fall through to an unmetered query when its cache is disabled.
/// As in query_closure, propagate bottom only across mutual named subsumptions
/// and follow top through hidden names, stopping at unsatisfiable rows.
fn type_closure(
    sat: &Saturation,
    s: &Scratch<'_>,
    retained: &mut Held<'_>,
) -> Result<(FxHashSet<Ex>, Vec<Ex>), ScanStop> {
    use super::index::{Node, TOP};
    #[cfg(test)]
    WALK_PHASE.set(Some(WalkPhase::Bottom));
    let mut scratch = Held::new(s.meter);
    let mut stack = Vec::new();
    let mut row = Vec::new();
    let mut bottom = FxHashSet::default();
    for (i, &met) in sat.interner.met.iter().enumerate() {
        s.scan_step()?;
        if met
            && let Some(e) = sat.interner.get(&Node::Class(i as u32))
            && sat.is_bottom(e)
            && retained.insert_set(&mut bottom, e, s)?
        {
            scratch.push_vec(&mut stack, e, s)?;
        }
    }
    while let Some(e) = stack.pop() {
        s.scan_step()?;
        // Test the reverse edge only after releasing the source context lock.
        row.clear();
        sat.visit_all_named_subsumers(
            e,
            || s.scan_step(),
            |x| {
                scratch.push_vec(&mut row, x, s)?;
                Ok(())
            },
        )?;
        for &x in &row {
            s.scan_step()?;
            #[cfg(test)]
            if sat.worlds.contains_key(&x) {
                WALK_PHASE.set(Some(WalkPhase::ReverseWorld));
            }
            if sat.is_visible_class(x)
                && !bottom.contains(&x)
                && sat.raw_has_subsumer_poll(x, e, || s.scan_step())?
                && retained.insert_set(&mut bottom, x, s)?
            {
                scratch.push_vec(&mut stack, x, s)?;
            }
            #[cfg(test)]
            WALK_PHASE.set(Some(WalkPhase::Bottom));
        }
    }
    #[cfg(test)]
    WALK_PHASE.set(Some(WalkPhase::Top));
    let mut top = Vec::new();
    let mut seen = FxHashSet::default();
    scratch.insert_set(&mut seen, TOP, s)?;
    scratch.push_vec(&mut stack, TOP, s)?;
    let closed = sat.top_row_closed();
    while let Some(e) = stack.pop() {
        s.scan_step()?;
        if e != TOP && closed {
            if !sat.is_bottom(e) {
                retained.push_vec(&mut top, e, s)?;
            }
            continue;
        }
        let status = sat.visit_satisfiable_named_subsumers(
            e,
            || s.scan_step(),
            |x| {
                if !bottom.contains(&x) && scratch.insert_set(&mut seen, x, s)? {
                    scratch.push_vec(&mut stack, x, s)?;
                }
                Ok(())
            },
        )?;
        if e == TOP || status != Some(true) {
            retained.push_vec(&mut top, e, s)?;
        }
    }
    #[cfg(test)]
    WALK_PHASE.set(None);
    Ok((bottom, top))
}

fn types_fast(
    sat: &Saturation,
    tax: &Taxonomy,
    names: &[&NamedIndividual],
    plain: bool,
    s: &Scratch<'_>,
) -> Result<Option<Vec<u64>>, Error> {
    let mark = s.meter.mark();
    let found = types_fast_inner(sat, tax, names, plain, s);
    let kept = match &found {
        Ok(Some(pairs)) => vec_bytes(pairs),
        _ => 0,
    };
    s.meter.settle(mark, 0, kept);
    found
}

fn types_fast_inner(
    sat: &Saturation,
    tax: &Taxonomy,
    names: &[&NamedIndividual],
    plain: bool,
    s: &Scratch<'_>,
) -> Result<Option<Vec<u64>>, Error> {
    use super::index::{BOTTOM, Ex, Node};

    let keep_name = |iri: &str| !sat.reduced || !iri.starts_with(super::dl_reduce::PREFIX);
    let listed = |i: &NamedIndividual| !super::index::is_anonymous(i) && keep_name(i.as_str());

    if names.is_empty() {
        let visited = sat.try_visit_met_individuals(
            || s.scan_step(),
            |_, ind| {
                if listed(ind) {
                    Err(ScanStop::Over)
                } else {
                    Ok(())
                }
            },
        );
        return ScanStop::finish(visited.map(|()| Vec::new()));
    }

    s.grow(crate::classify::hash_table_size(
        names.len(),
        size_of::<(&str, u32)>(),
    ))?;
    let mut name_to_idx: FxHashMap<&str, u32> =
        FxHashMap::with_capacity_and_hasher(names.len(), Default::default());
    for (i, &n) in names.iter().enumerate() {
        if i.is_multiple_of(32) {
            poll(s.limits)?;
        }
        name_to_idx.insert(n.as_str(), i as u32);
    }

    s.grow(names.len().saturating_mul(size_of::<Ex>()))?;
    let mut ind_ex: Vec<Ex> = vec![u32::MAX; names.len()];
    let mut extra_ind_ex: Vec<(u32, Ex)> = Vec::new();
    let mut met_count = 0usize;
    let visited = sat.try_visit_met_individuals(
        || s.scan_step(),
        |ex, ind| {
            if !listed(ind) {
                return Ok(());
            }
            let &idx = name_to_idx.get(ind.as_str()).ok_or(ScanStop::Over)?;
            met_count += 1;
            let slot = &mut ind_ex[idx as usize];
            if *slot == u32::MAX {
                *slot = ex;
            } else if *slot != ex {
                s.push(&mut extra_ind_ex, (idx, ex))?;
            }
            Ok(())
        },
    );
    drop(name_to_idx);
    if ScanStop::finish(visited)?.is_none() {
        return Ok(None);
    }
    if met_count == 0 {
        return Ok(Some(Vec::new()));
    }
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    scan.sort_unique(&mut extra_ind_ex)?;

    let mut closure = Held::new(s.meter);
    let Some((bottom, top)) = ScanStop::finish(type_closure(sat, s, &mut closure))? else {
        return Ok(None);
    };
    let unsatisfiable = |e: Ex| e == BOTTOM || bottom.contains(&e) || sat.is_bottom(e);

    const SKIP: u32 = u32::MAX;
    const DECLINE: u32 = u32::MAX - 1;
    let n_static = sat.interner.nodes.len();
    s.grow(n_static.saturating_mul(size_of::<u32>()))?;
    let mut ex_to_node = vec![SKIP; n_static];
    let dictionary = NodeNames::new(tax, s)?;
    let names = dictionary.table.as_ref().map(|(table, _)| table);
    fill_rows(&mut ex_to_node, s.limits, MIN_AXIOMS, |e, slot| {
        match sat.interner.nodes[e] {
            Node::Class(id) if sat.interner.met.get(id as usize).copied().unwrap_or(false) => {
                let c = sat.interner.classes[id as usize].as_str();
                if keep_name(c) && !unsatisfiable(e as Ex) && !(plain && guarded::ours(c)) {
                    *slot = match names.map_or_else(
                        || tax.node_of_iri(c),
                        |table| table.node_of(tax, &sat.interner.classes[id as usize]),
                    ) {
                        Some(n) => n as u32,
                        None => DECLINE,
                    };
                }
            }
            Node::Top if !unsatisfiable(e as Ex) => {
                *slot = match tax.node_of_iri(crate::vocab::OWL_THING) {
                    Some(n) => n as u32,
                    None => DECLINE,
                };
            }
            _ => {}
        }
        Ok(())
    })?;
    drop(dictionary);

    let Some(thing_node) = tax.node_of_iri(crate::vocab::OWL_THING) else {
        return Ok(None);
    };
    let thing_node = thing_node as u32;
    let mut top_nodes: Vec<u32> = Vec::new();
    let mut top_raw_count: usize = 1;
    for (idx, &e) in top.iter().enumerate() {
        if idx.is_multiple_of(32) {
            poll(s.limits)?;
        }
        if (e as usize) >= n_static {
            continue;
        }
        let m = ex_to_node[e as usize];
        if m == SKIP {
            continue;
        }
        if m == DECLINE {
            return Ok(None);
        }
        top_raw_count += 1;
        s.push(&mut top_nodes, m)?;
    }
    s.push(&mut top_nodes, thing_node)?;
    scan.sort_unique(&mut top_nodes)?;
    drop((bottom, top, closure));

    // One context per individual permits a disjoint output range.
    // Aliases with several context IDs use the ordered union below.
    if extra_ind_ex.is_empty()
        && ind_ex.len() >= MIN_AXIOMS
        && threads_of(s.limits) > 1
        && s.limits.charge.is_none()
        && let Some((result, work)) =
            type_ranges(sat, &ind_ex, &top_nodes, top_raw_count, &ex_to_node, s)?
    {
        return Ok(s.spend(work)?.then_some(result));
    }

    let mut pairs: Vec<u64> = Vec::new();
    let mut local: Vec<u32> = Vec::new();
    let mut extra_pos = 0usize;

    let mut prev_single_ex: Option<Ex> = None;
    let mut prev_single_raw: usize = 0;

    for (i, &first_ex) in ind_ex.iter().enumerate() {
        scan.step()?;
        if first_ex == u32::MAX {
            continue;
        }
        let has_extra = extra_pos < extra_ind_ex.len() && extra_ind_ex[extra_pos].0 == i as u32;
        if !has_extra && prev_single_ex == Some(first_ex) {
            if !s.spend(prev_single_raw)? {
                return Ok(None);
            }
            let hi = (i as u64) << 32;
            s.reserve(&mut pairs, local.len())?;
            for &n in &local {
                scan.step()?;
                pairs.push(hi | n as u64);
            }
            continue;
        }
        local.clear();
        let mut raw_types = top_raw_count;
        let collect_ex = |scan: &mut TerminologyScan<'_>,
                          ex: Ex,
                          local: &mut Vec<u32>,
                          raw_types: &mut usize|
         -> Result<bool, Error> {
            let mut complete = true;
            // The same visitor handles ordinary contexts and world rows.
            sat.visit_satisfiable_named_subsumers(
                ex,
                || scan.step(),
                |sub| {
                    if let Some(&m) = ex_to_node.get(sub as usize) {
                        match m {
                            SKIP => {}
                            DECLINE => complete = false,
                            _ => {
                                *raw_types += 1;
                                s.push(local, m)?;
                            }
                        }
                    }
                    Ok(())
                },
            )?;
            Ok(complete)
        };
        if !collect_ex(&mut scan, first_ex, &mut local, &mut raw_types)? {
            return Ok(None);
        }
        while extra_pos < extra_ind_ex.len() && extra_ind_ex[extra_pos].0 == i as u32 {
            scan.step()?;
            raw_types += top_raw_count;
            if !collect_ex(
                &mut scan,
                extra_ind_ex[extra_pos].1,
                &mut local,
                &mut raw_types,
            )? {
                return Ok(None);
            }
            extra_pos += 1;
        }
        if !s.spend(raw_types)? {
            return Ok(None);
        }
        s.reserve(&mut local, top_nodes.len())?;
        for &v in &top_nodes {
            scan.step()?;
            local.push(v);
        }
        scan.sort_unique(&mut local)?;
        prev_single_ex = (!has_extra).then_some(first_ex);
        prev_single_raw = raw_types;
        let hi = (i as u64) << 32;
        s.reserve(&mut pairs, local.len())?;
        for &n in &local {
            scan.step()?;
            pairs.push(hi | n as u64);
        }
    }
    Ok(Some(pairs))
}

/// Size disjoint ranges from frozen contexts. Compact in order after
/// joining, keeping the same sorted (individual, class) keys and work
/// debit as the serial walk. Refused scratch leaves the walk available.
fn type_ranges(
    sat: &Saturation,
    individuals: &[Ex],
    top: &[u32],
    top_raw: usize,
    nodes: &[u32],
    s: &Scratch<'_>,
) -> Result<Option<(Vec<u64>, usize)>, Error> {
    const BLOCK: usize = 512;
    // Count repeated contexts separately. Hidden labels can make this
    // estimate high, so leave the precise debit to the serial walk on refusal.
    let mut remaining = ROW_WORK.saturating_sub(s.work.get());
    if individuals.len() > remaining {
        return Ok(None);
    }
    let mut held = Held::new(s.meter);
    let mut parts = Vec::new();
    if held
        .reserve_vec(&mut parts, individuals.len().div_ceil(BLOCK), s)
        .is_err()
    {
        return Ok(None);
    }
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    let context = |e: Ex| sat.ctx.get(e as usize).and_then(|c| c.get());
    for chunk in individuals.chunks(BLOCK) {
        let mut len = 0usize;
        for &e in chunk {
            scan.step()?;
            #[cfg(test)]
            SIZED_ROWS.with(|v| v.set(v.get().saturating_add(1)));
            if e != Ex::MAX {
                let subs = context(e).map_or(0, |c| c.st.lock().subs.len());
                let Some(left) = remaining.checked_sub(top_raw.max(top.len()).saturating_add(subs))
                else {
                    return Ok(None);
                };
                remaining = left;
                len = len.saturating_add(top.len()).saturating_add(subs);
            }
        }
        let mut keys = Vec::<u64>::new();
        if held.reserve_vec(&mut keys, len, s).is_err() {
            return Ok(None);
        }
        parts.push((keys, Some(0usize)));
    }
    let limits = s.limits;
    fill_rows(&mut parts, limits, 1, |block, (keys, work)| {
        let mut scan = TerminologyScan { limits, steps: 0 };
        let start = block * BLOCK;
        let mut raw = 0usize;
        for (i, &e) in individuals.iter().enumerate().skip(start).take(BLOCK) {
            scan.step()?;
            if e == Ex::MAX {
                continue;
            }
            let hi = (i as u64) << 32;
            raw = raw.saturating_add(top_raw);
            for &n in top {
                scan.step()?;
                keys.push(hi | u64::from(n));
            }
            if let Some(c) = context(e) {
                let st = c.st.lock();
                if !st.bottom {
                    for &sub in &st.subs {
                        scan.step()?;
                        let Some(&n) = nodes.get(sub as usize) else {
                            continue;
                        };
                        if n == u32::MAX {
                            continue;
                        }
                        if n == u32::MAX - 1 {
                            *work = None;
                            return Ok(());
                        }
                        raw = raw.saturating_add(1);
                        keys.push(hi | u64::from(n));
                    }
                }
            }
        }
        *work = Some(raw);
        scan.sort_unique(keys)
    })?;
    let mut count = 0usize;
    let mut work = 0usize;
    for (keys, raw) in &parts {
        scan.step()?;
        let Some(n) = raw else { return Ok(None) };
        work = work.saturating_add(*n);
        count = count.saturating_add(keys.len());
    }
    let mut result = Vec::new();
    if s.reserve(&mut result, count).is_err() {
        return Ok(None);
    }
    for (keys, _) in parts {
        scan.step()?;
        for chunk in keys.chunks(64) {
            poll(limits)?;
            result.extend_from_slice(chunk);
        }
    }
    Ok(Some((result, work)))
}

struct Upper {
    tax: Taxonomy,
    rows: Closure,
    /// pairs of an individual and a node of this bound's taxonomy
    types: Vec<u64>,
    /// whether the bound is guarded, so that the probe of a class answers for it
    probed: bool,
    /// whether a class without a probe answers for itself, as in a split bound
    own: bool,
    /// bitset of nodes of `tax` that carry a probe-free class (`X ⊑ P_k` directly)
    direct: Box<[u64]>,
    /// bytes charged to the call's meter for this bound, freed when it drops
    bytes: usize,
}

impl Upper {
    fn is_direct(&self, node: usize) -> bool {
        self.direct
            .get(node / 64)
            .is_some_and(|w| w >> (node % 64) & 1 == 1)
    }
}

/// An upper bound read against one lower bound.
struct Against {
    /// this bound's node that answers for each node of the lower bound: the node of its
    /// first class, and in a guarded bound the node of that class's probe
    node_of: Vec<u32>,
    /// this bound's node of the first class of each node of the lower bound
    class_of: Vec<u32>,
    /// the lower bound's nodes of the classes of each of this bound's nodes
    lower_of: Vec<Box<[u32]>>,
}

fn metered_probe<'a>(name: &str, buf: &'a mut String, s: &Scratch<'_>) -> Result<&'a str, Error> {
    let required = guarded::probe_len(name);
    if required > buf.capacity() {
        s.grow(required)?;
        let old = buf.capacity();
        buf.clear();
        buf.reserve_exact(required);
        s.meter.free(old);
    }
    Ok(guarded::probe_into(name, buf))
}

fn against(up: &Upper, low: &Taxonomy, s: &Scratch<'_>) -> Result<Option<Against>, Error> {
    let n = low.nodes().len();
    s.grow(2 * n * size_of::<u32>() + up.tax.nodes().len() * size_of::<Box<[u32]>>())?;
    let mut node_of = vec![u32::MAX; n];
    let mut class_of = vec![u32::MAX; n];
    let empty = low.node_of_iri(crate::vocab::OWL_NOTHING);
    let mut probe_buf = String::new();
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    for (i, node) in low.nodes().iter().enumerate() {
        scan.step()?;
        if !s.spend(1)? {
            return Ok(None);
        }
        if let Some(c) = node.classes.first() {
            let Some(m) = up.tax.node_of(c) else {
                return Ok(None);
            };
            class_of[i] = m as u32;
            node_of[i] = m as u32;
            // A class that the lower bound proved empty has no probe and is not read. A
            // class that only the witness run proved empty has none either, and the
            // bound then says nothing of that class.
            if up.probed && empty != Some(i) {
                let probe_iri = metered_probe(c.as_str(), &mut probe_buf, s)?;
                node_of[i] = match up.tax.node_of_iri(probe_iri) {
                    Some(p) => p as u32,
                    None if up.own || up.is_direct(m) => m as u32,
                    None => up.rows.bottom,
                };
            }
        }
    }
    s.meter.free(probe_buf.capacity());
    drop(probe_buf);
    let mut lower_of: Vec<Box<[u32]>> = vec![Box::default(); up.tax.nodes().len()];
    let mut row = Vec::new();
    for (m, node) in up.tax.nodes().iter().enumerate() {
        row.clear();
        for c in &node.classes {
            if !s.spend(1)? {
                return Ok(None);
            }
            let Some(l) = low.node_of(c) else {
                // the classes that a guarded bound makes up are not the ontology's
                if up.probed && guarded::ours(c.as_str()) {
                    continue;
                }
                return Ok(None);
            };
            s.push(&mut row, l as u32)?;
        }
        row.sort_unstable();
        row.dedup();
        s.grow(row.len() * size_of::<u32>())?;
        lower_of[m] = row.as_slice().into();
    }
    let row_bytes = vec_bytes(&row);
    drop(row);
    s.meter.free(row_bytes);
    Ok(Some(Against {
        node_of,
        class_of,
        lower_of,
    }))
}

/// The nodes of the lower bound whose rows the upper bounds do not close, and whether
/// the bounds leave the types of some individual apart. `None` past the work bound.
fn gaps(
    low: &Taxonomy,
    rows: &Closure,
    low_types: &[u64],
    uppers: &[Upper],
    s: &Scratch<'_>,
) -> Result<Option<(Vec<u32>, bool)>, Error> {
    let mark = s.meter.mark();
    let found = read_gaps(low, rows, low_types, uppers, s);
    let kept = match &found {
        Ok(Some((open, _))) => vec_bytes(open),
        _ => 0,
    };
    s.meter.settle(mark, 0, kept);
    found
}

fn read_gaps(
    low: &Taxonomy,
    rows: &Closure,
    low_types: &[u64],
    uppers: &[Upper],
    s: &Scratch<'_>,
) -> Result<Option<(Vec<u32>, bool)>, Error> {
    let mut read = Vec::new();
    for up in uppers {
        let Some(a) = against(up, low, s)? else {
            return Ok(None);
        };
        s.push(&mut read, a)?;
    }
    #[cfg(test)]
    tests::pressure(tests::Stage::Gaps, s)?;
    let mut open = Vec::new();
    let mut usable: Vec<(usize, u32)> = Vec::new();
    for (x, node) in low.nodes().iter().enumerate() {
        let x = x as u32;
        if x == rows.bottom || node.classes.is_empty() {
            continue;
        }
        usable.clear();
        for (k, up) in uppers.iter().enumerate() {
            let m = read[k].node_of[x as usize];
            if m != up.rows.bottom {
                s.push(&mut usable, (k, m))?;
            }
        }
        let Some(&(first, at)) = usable.first() else {
            s.push(&mut open, x)?;
            continue;
        };
        let above = &uppers[first].rows.above[at as usize];
        let mut apart = false;
        'row: for &m in std::iter::once(&at).chain(above.iter()) {
            for &l in read[first].lower_of[m as usize].iter() {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if rows.has(x, l) {
                    continue;
                }
                // every other bound that leaves the class satisfiable must agree
                let all = usable[1..].iter().all(|&(k, mine)| {
                    let theirs = read[k].class_of[l as usize];
                    theirs != u32::MAX && uppers[k].rows.has(mine, theirs)
                });
                if all {
                    apart = true;
                    break 'row;
                }
            }
        }
        if apart {
            s.push(&mut open, x)?;
        }
    }
    let usable_bytes = vec_bytes(&usable);
    drop(usable);
    s.meter.free(usable_bytes);
    // Stream the per-individual upper types against `low_types` in sorted individual
    // order, checking `low_types ⊆ mine` and intersecting `mine \ low_types` without
    // materializing a full mapped copy of `up.types`.
    let mut extra: Option<Vec<u64>> = None;
    for (k, up) in uppers.iter().enumerate() {
        let Some(next) =
            fold_types_stream(&up.types, &read[k].lower_of, low_types, extra.as_deref(), s)?
        else {
            return Ok(None);
        };
        if let Some(prev) = extra.replace(next) {
            let bytes = vec_bytes(&prev);
            drop(prev);
            s.meter.free(bytes);
        }
    }
    let apart = extra.is_none_or(|v| !v.is_empty());
    Ok(Some((open, apart)))
}

/// Streams one upper bound's sorted `(ind << 32 | up_node)` pairs in individual order,
/// verifies that `low_types` is a subset of the mapped lower-bound types, and returns the
/// sorted extra types: `mine \ low_types` when `cur_extra` is `None`, or `cur ∩ mine`
/// when `cur_extra` is `Some(cur)`. Returns `Ok(None)` when bound order breaks or the
/// work bound is exceeded.
fn fold_types_stream(
    up_types: &[u64],
    lower_of: &[Box<[u32]>],
    low_types: &[u64],
    cur_extra: Option<&[u64]>,
    s: &Scratch<'_>,
) -> Result<Option<Vec<u64>>, Error> {
    let mark = s.meter.mark();
    let res = fold_types_stream_inner(up_types, lower_of, low_types, cur_extra, s);
    let kept = match &res {
        Ok(Some(v)) => vec_bytes(v),
        _ => 0,
    };
    s.meter.settle(mark, 0, kept);
    res
}

fn fold_types_stream_inner(
    up_types: &[u64],
    lower_of: &[Box<[u32]>],
    low_types: &[u64],
    cur_extra: Option<&[u64]>,
    s: &Scratch<'_>,
) -> Result<Option<Vec<u64>>, Error> {
    let mut next_extra: Vec<u64> = Vec::new();
    let mut local: Vec<u32> = Vec::new();
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    let mut ui = 0usize;
    let mut li = 0usize;
    let mut ci = 0usize;
    let cur = cur_extra.unwrap_or(&[]);
    while ui < up_types.len() || li < low_types.len() {
        scan.step()?;
        if ui == up_types.len() {
            return Ok(None);
        }
        let u_ind = up_types[ui] >> 32;
        if li < low_types.len() && (low_types[li] >> 32) < u_ind {
            return Ok(None);
        }
        if cur_extra.is_some() {
            let c_start = ci;
            while ci < cur.len() && (cur[ci] >> 32) < u_ind {
                scan.step()?;
                ci += 1;
            }
            if ci > c_start && !s.spend(ci - c_start)? {
                return Ok(None);
            }
        }
        local.clear();
        while ui < up_types.len() && (up_types[ui] >> 32) == u_ind {
            scan.step()?;
            let un = (up_types[ui] & u32::MAX as u64) as usize;
            let mapped = &lower_of[un];
            if !mapped.is_empty() {
                if !s.spend(mapped.len())? {
                    return Ok(None);
                }
                s.reserve(&mut local, mapped.len())?;
                for &v in mapped {
                    scan.step()?;
                    local.push(v);
                }
            }
            ui += 1;
        }
        scan.sort_unique(&mut local)?;

        let l_start = li;
        while li < low_types.len() && (low_types[li] >> 32) == u_ind {
            scan.step()?;
            li += 1;
        }
        let low_slice = &low_types[l_start..li];
        if !low_slice.is_empty() && !s.spend(low_slice.len())? {
            return Ok(None);
        }

        let hi = u_ind << 32;
        let mut ml = 0usize;
        let mut ll = 0usize;
        while ll < low_slice.len() {
            scan.step()?;
            let lv = (low_slice[ll] & u32::MAX as u64) as u32;
            while ml < local.len() && local[ml] < lv {
                scan.step()?;
                if cur_extra.is_none() {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    s.push(&mut next_extra, hi | local[ml] as u64)?;
                }
                ml += 1;
            }
            if ml == local.len() || local[ml] != lv {
                return Ok(None);
            }
            ml += 1;
            ll += 1;
        }
        if cur_extra.is_none() {
            let rem = local.len() - ml;
            if rem > 0 {
                if !s.spend(rem)? {
                    return Ok(None);
                }
                s.reserve(&mut next_extra, rem)?;
                for &v in &local[ml..] {
                    scan.step()?;
                    next_extra.push(hi | v as u64);
                }
            }
        } else {
            let mut mi = 0usize;
            while ci < cur.len() && (cur[ci] >> 32) == u_ind {
                scan.step()?;
                if !s.spend(1)? {
                    return Ok(None);
                }
                let cv = (cur[ci] & u32::MAX as u64) as u32;
                while mi < local.len() && local[mi] < cv {
                    scan.step()?;
                    mi += 1;
                }
                if mi < local.len() && local[mi] == cv {
                    s.push(&mut next_extra, cur[ci])?;
                }
                ci += 1;
            }
        }
    }
    if cur_extra.is_some() && ci < cur.len() && !s.spend(cur.len() - ci)? {
        return Ok(None);
    }

    Ok(Some(next_extra))
}

/// The intersection of the upper bounds folded against one fixed lower bound.
///
/// Once the lower bound is final, each upper bound is folded in as soon as its run
/// finishes and then dropped, so that at most one upper bound lives beside the next run.
struct Cap {
    /// Counts from the last completed fold, including rows left bottom
    /// by the newest upper. Split search reads these between candidate runs.
    open_rows: OpenRows,
    /// consistent upper bounds folded so far
    count: usize,
    /// split upper bounds folded so far
    split: usize,
    /// Every surviving target was shunned by a non-collapsed, folded split.
    exhausted_targets: bool,
    /// guarded upper bounds folded so far
    guarded: usize,
    /// whether a bound could not be read, broke the bound order, or passed the work bound
    broken: bool,
    /// for each node of the lower bound: `None` until some bound leaves the class
    /// satisfiable, then the sorted lower-bound nodes that every such bound still places
    /// above it outside the lower bound's own row
    extras: Vec<Option<Vec<u32>>>,
    /// `None` until the first bound is folded, then the sorted `(individual, node)`
    /// pairs that every folded bound still gives outside the lower bound's own types
    extra_types: Option<Vec<u64>>,
    /// heap bytes currently held by `extras` and `extra_types` on the call's meter
    bytes: usize,
}

#[derive(Default)]
struct OpenRows {
    unsat: usize,
    satisfiable: usize,
    pairs: usize,
}

impl Cap {
    fn new(nodes: usize, s: &Scratch<'_>) -> Result<Self, Error> {
        let bytes = nodes.saturating_mul(size_of::<Option<Vec<u32>>>());
        s.grow(bytes)?;
        Ok(Cap {
            open_rows: OpenRows::default(),
            count: 0,
            split: 0,
            exhausted_targets: false,
            guarded: 0,
            broken: false,
            extras: vec![None; nodes],
            extra_types: None,
            bytes,
        })
    }

    /// Discard unrequested comparisons only after a consistent upper
    /// bound has been found. Keep a whole low equivalence class whenever
    /// it contains a probe. A target still needs a proof for every source
    /// which every upper made bottom.
    fn restrict_probes(
        &mut self,
        probes: Option<super::definition_projection::Probes>,
        low: &Taxonomy,
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        use super::definition_projection::Probes;
        let Some(kind) = probes else {
            return Ok(true);
        };
        if self.count == 0 {
            return Ok(true);
        }
        let mut open = OpenRows::default();
        for (i, node) in low.nodes().iter().enumerate() {
            if !s.spend_with_poll_interval(1 + node.classes.len(), 32)? {
                return Ok(false);
            }
            if i == taxonomy::BOTTOM_NODE || node.classes.is_empty() {
                continue;
            }
            let slot = &mut self.extras[i];
            match kind {
                Probes::Source if !kind.required(&node.classes) => {
                    slot.get_or_insert_with(Vec::new).clear();
                }
                Probes::Joint
                    if i != taxonomy::TOP_NODE
                        && node
                            .classes
                            .iter()
                            .all(|c| super::definition_projection::proxy_id(c, "R:").is_some()) =>
                {
                    slot.get_or_insert_with(Vec::new).clear();
                }
                Probes::Target | Probes::Joint => {
                    if let Some(row) = slot {
                        let mut kept = 0;
                        for j in 0..row.len() {
                            let target = &low.nodes()[row[j] as usize].classes;
                            if !s.spend_with_poll_interval(1 + target.len(), 32)? {
                                return Ok(false);
                            }
                            if kind.required(target) {
                                row[kept] = row[j];
                                kept += 1;
                            }
                        }
                        row.truncate(kept);
                    }
                }
                _ => {}
            }
            match slot {
                None => open.unsat += 1,
                Some(v) if !v.is_empty() => {
                    open.satisfiable += 1;
                    open.pairs += v.len();
                }
                _ => {}
            }
        }
        self.open_rows = open;
        Ok(true)
    }

    fn settle_meter(&self, mark: usize, before: usize, meter: &Meter<'_>) {
        if self.bytes >= before {
            meter.settle(mark, 0, self.bytes - before);
        } else {
            meter.settle(mark, before - self.bytes, 0);
        }
    }

    /// Folds one consistent upper bound into the intersection. Returns `Ok(false)` and
    /// marks [`Self::broken`] when the bound cannot be read against `low`, breaks the
    /// bound order on individual types, or passes the call's work bound.
    fn fold(
        &mut self,
        up: &Upper,
        low: &Taxonomy,
        rows: &Closure,
        low_types: &[u64],
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        let mark = s.meter.mark();
        let before = self.bytes;
        let folded = self.fold_rows(up, low, rows, low_types, s);
        self.settle_meter(mark, before, s.meter);
        folded
    }

    fn fold_rows(
        &mut self,
        up: &Upper,
        low: &Taxonomy,
        rows: &Closure,
        low_types: &[u64],
        s: &Scratch<'_>,
    ) -> Result<bool, Error> {
        let Some(a) = against(up, low, s)? else {
            self.broken = true;
            return Ok(false);
        };
        let Some(next_extra_types) = fold_types_stream(
            &up.types,
            &a.lower_of,
            low_types,
            self.extra_types.as_deref(),
            s,
        )?
        else {
            self.broken = true;
            return Ok(false);
        };

        let mut open = OpenRows::default();
        for (x, node) in low.nodes().iter().enumerate() {
            if !s.spend_with_poll_interval(1, 32)? {
                self.broken = true;
                return Ok(false);
            }
            let x = x as u32;
            if x == rows.bottom || node.classes.is_empty() {
                continue;
            }
            let m = a.node_of[x as usize];
            let extra = &mut self.extras[x as usize];
            match extra {
                _ if m == up.rows.bottom => {}
                None => {
                    let mut row = Vec::new();
                    let above = &up.rows.above[m as usize];
                    for &u in std::iter::once(&m).chain(above.iter()) {
                        for &l in a.lower_of[u as usize].iter() {
                            if !s.spend_with_poll_interval(1, 32)? {
                                self.broken = true;
                                return Ok(false);
                            }
                            if !rows.has(x, l) {
                                s.push(&mut row, l)?;
                            }
                        }
                    }
                    sort(&mut row, s.limits)?;
                    row.dedup();
                    row.shrink_to_fit();
                    self.bytes = self.bytes.saturating_add(vec_bytes(&row));
                    *extra = Some(row);
                }
                Some(cur) => {
                    let mut kept = 0;
                    for i in 0..cur.len() {
                        if !s.spend_with_poll_interval(1, 32)? {
                            self.broken = true;
                            return Ok(false);
                        }
                        let theirs = a.class_of[cur[i] as usize];
                        if theirs != u32::MAX && up.rows.has(m, theirs) {
                            cur[kept] = cur[i];
                            kept += 1;
                        }
                    }
                    cur.truncate(kept);
                    if cur.is_empty() {
                        let old = vec_bytes(cur);
                        *cur = Vec::new();
                        self.bytes = self.bytes.saturating_sub(old);
                    }
                }
            }
            match extra {
                None => open.unsat += 1,
                Some(v) if !v.is_empty() => {
                    open.satisfiable += 1;
                    open.pairs = open.pairs.saturating_add(v.len());
                }
                Some(_) => {}
            }
        }
        self.open_rows = open;

        let old_et = self.extra_types.as_ref().map_or(0, vec_bytes);
        let new_et = vec_bytes(&next_extra_types);
        self.bytes = self.bytes.saturating_sub(old_et).saturating_add(new_et);
        self.extra_types = Some(next_extra_types);
        self.count += 1;
        Ok(true)
    }

    /// Folds a consistent complete upper-bound `Saturation` directly into this `Cap`
    /// without constructing a transitively reduced `Taxonomy` or its `Closure`.
    /// Returns `Ok(Some(this_unsat))` on success, or `Ok(None)` when the bound breaks
    /// invariants or hits the scratch work limit.
    #[allow(clippy::too_many_arguments)]
    fn fold_sat(
        &mut self,
        up: &Saturation,
        low: &Taxonomy,
        rows: &Closure,
        individuals: &[&NamedIndividual],
        low_types: &[u64],
        probed: bool,
        own: bool,
        classes_only: bool,
        direct_low: Option<&[bool]>,
        s: &Scratch<'_>,
    ) -> Result<Option<usize>, Error> {
        let mark = s.meter.mark();
        let before = self.bytes;
        let res = self.fold_sat_rows(
            up,
            low,
            rows,
            individuals,
            low_types,
            probed,
            own,
            classes_only,
            direct_low,
            s,
        );
        self.settle_meter(mark, before, s.meter);
        let result = ScanStop::finish(res)?.flatten();
        self.broken |= result.is_none();
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn fold_sat_rows(
        &mut self,
        up: &Saturation,
        low: &Taxonomy,
        rows: &Closure,
        individuals: &[&NamedIndividual],
        low_types: &[u64],
        probed: bool,
        own: bool,
        classes_only: bool,
        direct_low: Option<&[bool]>,
        s: &Scratch<'_>,
    ) -> Result<Option<usize>, ScanStop> {
        let n_low = low.nodes().len();
        let n_expr = up.interner.nodes.len();
        s.grow(
            n_expr
                .saturating_add(n_low.saturating_mul(2))
                .saturating_mul(size_of::<u32>()),
        )?;
        let mut expr_to_low: Vec<u32> = vec![u32::MAX; n_expr];
        if (super::index::TOP as usize) < n_expr {
            expr_to_low[super::index::TOP as usize] = rows.top;
        }
        let dense = n_low >= MIN_CLASSES;
        let mut class_ex_of = vec![u32::MAX; n_low];
        let mut answer_ex_of = vec![u32::MAX; n_low];
        if dense {
            // The quotient belongs to this lower, the expression numbers
            // to this upper. Never reuse IDs from a different dictionary.
            let dictionary = NodeNames::new(low, s)?;
            let names = dictionary.table.as_ref().map(|(t, _)| t);
            fill_rows(&mut expr_to_low, s.limits, MIN_AXIOMS, |e, target| {
                if let index::Node::Class(id) = up.interner.nodes[e]
                    && up.interner.met.get(id as usize).copied().unwrap_or(false)
                {
                    let c = &up.interner.classes[id as usize];
                    if let Some(x) = names.map_or_else(|| low.node_of(c), |t| t.node_of(low, c)) {
                        *target = x as u32;
                    }
                }
                Ok(())
            })?;
            class_ex_of[rows.top as usize] = index::TOP;
        }
        let mut bottom = FxHashSet::default();
        let mut queue = Vec::new();
        for (id, &is_met) in up.interner.met.iter().enumerate() {
            s.scan_step()?;
            if !is_met {
                continue;
            }
            let c = &up.interner.classes[id];
            let Some(e) = up.interner.get(&super::index::Node::Class(id as u32)) else {
                continue;
            };
            if up.is_bottom(e) && s.hash_set_insert(&mut bottom, e)? {
                s.push(&mut queue, e)?;
            }
            if dense {
                let x = expr_to_low[e as usize];
                if x != u32::MAX {
                    if low.node(x as usize).classes.first() == Some(c) {
                        class_ex_of[x as usize] = e;
                    }
                } else if !(probed && guarded::ours(c.as_str())) {
                    return Ok(None);
                }
            } else if let Some(l) = low.node_of(c) {
                if (e as usize) < n_expr {
                    expr_to_low[e as usize] = l as u32;
                }
            } else if !(probed && guarded::ours(c.as_str())) {
                return Ok(None);
            }
        }
        // Lift bottom through mutual subsumption as query_closure does. Check
        // the reverse edge after the visitor has released the context lock.
        let mut candidates = Vec::new();
        // A world stores a linear list. Charge and poll each inspected
        // entry on the serial path, including during bottom propagation.
        let has_subsumer = |a, b| -> Result<bool, ScanStop> {
            if !up.worlds.is_empty()
                && a != b
                && let Some((_, world)) = up.worlds.get(&a)
            {
                return s.scan_any(world, |&e| Ok(e == b));
            }
            Ok(up.raw_has_subsumer(a, b))
        };
        while let Some(u) = queue.pop() {
            s.scan_step()?;
            candidates.clear();
            up.visit_all_named_subsumers(
                u,
                || s.scan_step(),
                |e| {
                    if up.is_visible_class(e) && !bottom.contains(&e) {
                        s.push(&mut candidates, e)?;
                    }
                    Ok(())
                },
            )?;
            for &e in &candidates {
                s.scan_step()?;
                if has_subsumer(e, u)? && s.hash_set_insert(&mut bottom, e)? {
                    s.push(&mut queue, e)?;
                }
            }
        }
        let unsatisfiable = |e| e == super::index::BOTTOM || bottom.contains(&e) || up.is_bottom(e);
        let this_unsat = 1 + bottom.len();
        let mut probe_buf = String::new();
        if dense && probed {
            // Decode only exact root probes, never filler probes. Require
            // the canonical member even for an equivalence class.
            for (id, &met) in up.interner.met.iter().enumerate() {
                if id.is_multiple_of(64) {
                    poll(s.limits)?;
                }
                if !met {
                    continue;
                }
                let Some(tag) = up.interner.classes[id].as_str().strip_prefix(guarded::OURS) else {
                    continue;
                };
                let name = match tag {
                    "p0" => crate::vocab::OWL_THING,
                    _ => match tag.strip_prefix("c:") {
                        Some(c) if c != crate::vocab::OWL_THING => c,
                        _ => continue,
                    },
                };
                if let Some(source) = up.met_class_ex(name)
                    && let Some(&x) = expr_to_low.get(source as usize)
                    && x != u32::MAX
                    && class_ex_of[x as usize] == source
                    && let Some(probe) = up.interner.get(&index::Node::Class(id as u32))
                {
                    answer_ex_of[x as usize] = probe;
                }
            }
        }
        // Even a first fold can be retried with a partially populated cap.
        // Establish its starting counts while mapping the visible sources.
        let mut initial = OpenRows::default();
        for (x, node) in low.nodes().iter().enumerate() {
            s.scan_step()?;
            let x_u32 = x as u32;
            let Some(c) = node.classes.first() else {
                continue;
            };
            if x_u32 == rows.bottom {
                continue;
            }
            if self.count == 0 {
                match &self.extras[x] {
                    None => initial.unsat = initial.unsat.saturating_add(1),
                    Some(v) if !v.is_empty() => {
                        initial.satisfiable = initial.satisfiable.saturating_add(1);
                        initial.pairs = initial.pairs.saturating_add(v.len());
                    }
                    Some(_) => {}
                }
            }
            let source = if dense {
                (class_ex_of[x] != u32::MAX).then_some(class_ex_of[x])
            } else {
                up.met_class_ex(c.as_str())
            };
            let Some(e) = source else {
                // Missing targets are empty in the module extension. Every
                // open source must still be present, even if only declared.
                if classes_only && self.extras[x].as_ref().is_some_and(Vec::is_empty) {
                    continue;
                }
                return Ok(None);
            };
            class_ex_of[x] = e;
            answer_ex_of[x] = if probed {
                let probe = if dense {
                    (answer_ex_of[x] != u32::MAX).then_some(answer_ex_of[x])
                } else {
                    up.met_class_ex(metered_probe(c.as_str(), &mut probe_buf, s)?)
                };
                if let Some(p) = probe {
                    p
                } else if own || direct_low.is_some_and(|d| d.get(x).copied().unwrap_or(false)) {
                    e
                } else {
                    u32::MAX
                }
            } else {
                e
            };
        }
        // Compute all `low` nodes equivalent to `owl:Thing` in `up` (transitively through
        // hidden internal classes, matching `taxonomy::lift_top`).
        let mut top_low: Vec<u32> = Vec::new();
        s.push(&mut top_low, rows.top)?;
        s.push(&mut queue, super::index::TOP)?;
        let mut top_seen = FxHashSet::default();
        s.hash_set_insert(&mut top_seen, super::index::TOP)?;
        while let Some(u) = queue.pop() {
            s.scan_step()?;
            if unsatisfiable(u) {
                if u == super::index::TOP {
                    return Ok(None);
                }
                continue;
            }
            if let Some(&l) = expr_to_low.get(u as usize)
                && l != u32::MAX
            {
                s.push(&mut top_low, l)?;
            }
            up.visit_satisfiable_named_subsumers(
                u,
                || s.scan_step(),
                |e| {
                    if s.hash_set_insert(&mut top_seen, e)? {
                        s.push(&mut queue, e)?;
                    }
                    Ok(())
                },
            )?;
        }
        sort(&mut top_low, s.limits)?;
        top_low.dedup();

        // Stream met types into lower-bound coordinates. The two closures
        // above already cover universal types and all visible bottom classes.
        let mut mine = Vec::new();
        if !individuals.is_empty() {
            if up.dirty || up.index.is_none() || !up.consistent || up.split_answer.is_some() {
                return Ok(None);
            }
            up.try_visit_met_individuals(
                || s.scan_step(),
                |ex, ind| {
                    if super::index::is_anonymous(ind)
                        || (up.reduced && ind.as_str().starts_with(dl_reduce::PREFIX))
                    {
                        return Ok(());
                    }
                    let i = individuals
                        .binary_search_by(|n| n.as_str().cmp(ind.as_str()))
                        .map_err(|_| ScanStop::Over)?;
                    let hi = (i as u64) << 32;
                    up.visit_satisfiable_named_subsumers(
                        ex,
                        || s.scan_step(),
                        |e| {
                            if !bottom.contains(&e)
                                && let Some(&l) = expr_to_low.get(e as usize)
                                && l != u32::MAX
                            {
                                s.push(&mut mine, hi | l as u64)?;
                            }
                            Ok(())
                        },
                    )?;
                    for &tl in &top_low {
                        s.scan_step()?;
                        s.push(&mut mine, hi | tl as u64)?;
                    }
                    Ok(())
                },
            )?;
        }
        sort(&mut mine, s.limits)?;
        mine.dedup();
        for p in low_types {
            s.scan_step()?;
            if mine.binary_search(p).is_err() {
                return Ok(None);
            }
        }
        let next_extra_types = match &self.extra_types {
            None => {
                let mut v = Vec::new();
                for &p in &mine {
                    s.scan_step()?;
                    if low_types.binary_search(&p).is_err() {
                        s.push(&mut v, p)?;
                    }
                }
                v.shrink_to_fit();
                v
            }
            Some(cur) => {
                let mut v = Vec::new();
                for &p in cur {
                    s.scan_step()?;
                    if mine.binary_search(&p).is_ok() {
                        s.push(&mut v, p)?;
                    }
                }
                v.shrink_to_fit();
                v
            }
        };
        drop(mine);

        if self.count == 0 {
            self.open_rows = initial;
        }
        // Stage known-row intersections before mutating the cap. Unknown
        // rows still require the full source/probe checks below.
        let mut proposals = Held::new(s.meter);
        let mut keep = Vec::new();
        let mut offsets = Vec::new();
        #[cfg(test)]
        {
            FOLD_BASE.set(s.meter.mark());
            tests::PROPOSAL_WORK.set(s.work.get());
            tests::PROPOSED.set(false);
        }
        let pairs = self.open_rows.pairs;
        let proposal_bytes = n_low
            .saturating_mul(size_of::<usize>())
            .saturating_add(pairs.saturating_mul(size_of::<(Ex, u32)>()));
        // The commit walk charges one step per source and known pair.
        // Only speculate when that entire walk fits and each worker
        // lookup is bounded. Unknown rows are still read serially.
        if pairs >= MIN_CLASSES
            && up.worlds.is_empty()
            && n_low.saturating_add(pairs) <= ROW_WORK.saturating_sub(s.work.get())
            && threads_of(s.limits) > 1
            && s.limits.charge.is_none()
            && proposals.grow(proposal_bytes, s).is_ok()
        {
            #[cfg(test)]
            tests::PROPOSED.set(true);
            offsets.reserve_exact(n_low);
            keep.reserve_exact(pairs);
            for (x, extra) in self.extras.iter().enumerate() {
                if x.is_multiple_of(64) {
                    poll(s.limits)?;
                }
                offsets.push(keep.len());
                if let Some(row) = extra {
                    for &target in row {
                        if keep.len().is_multiple_of(64) {
                            poll(s.limits)?;
                        }
                        if keep.len() >= pairs {
                            return Ok(None);
                        }
                        keep.push((answer_ex_of[x], target));
                    }
                }
            }
            fill_rows(&mut keep, s.limits, MIN_CLASSES / 2, |_, (ans, target)| {
                let theirs = class_ex_of[*target as usize];
                if *ans != u32::MAX
                    && (theirs == u32::MAX || !up.raw_has_subsumer(*ans, theirs))
                    && top_low.binary_search(target).is_err()
                {
                    *target = u32::MAX;
                }
                Ok(())
            })?;
        }
        // Publish each completed intersection with its counters. A refusal
        // on a later row leaves these sound reductions usable on retry.
        for (x, node) in low.nodes().iter().enumerate() {
            s.scan_step()?;
            let x_u32 = x as u32;
            if x_u32 == rows.bottom || node.classes.is_empty() {
                continue;
            }
            let ans_ex = answer_ex_of[x];
            let extra = &mut self.extras[x];
            if classes_only
                && extra.as_ref().is_none_or(|row| !row.is_empty())
                && !started(up, ans_ex)
            {
                // An unstarted source can never refute an open pair.
                return Ok(None);
            }
            match extra {
                _ if ans_ex == u32::MAX || unsatisfiable(ans_ex) => {}
                None => {
                    // The remaining proposals are optional. Release both
                    // vectors before any mandatory row allocation and
                    // intersect subsequent known rows directly.
                    if !offsets.is_empty() {
                        offsets = Vec::new();
                        keep = Vec::new();
                        proposals.release(proposal_bytes);
                    }
                    let mut row: Vec<u32> = Vec::new();
                    if let Some(&self_l) = expr_to_low.get(ans_ex as usize)
                        && self_l != u32::MAX
                        && !rows.has(x_u32, self_l)
                    {
                        s.push(&mut row, self_l)?;
                    }
                    for &tl in &top_low {
                        s.scan_step()?;
                        if !rows.has(x_u32, tl) {
                            s.push(&mut row, tl)?;
                        }
                    }
                    let visited_sat = up.visit_satisfiable_named_subsumers(
                        ans_ex,
                        || s.scan_step(),
                        |ex| {
                            if let Some(&l) = expr_to_low.get(ex as usize)
                                && l != u32::MAX
                                && !rows.has(x_u32, l)
                            {
                                s.push(&mut row, l)?;
                            }
                            Ok(())
                        },
                    )?;
                    if visited_sat != Some(true) {
                        sort(&mut row, s.limits)?;
                        row.dedup();
                        row.shrink_to_fit();
                        self.bytes = self.bytes.saturating_add(vec_bytes(&row));
                        self.open_rows.unsat = self.open_rows.unsat.saturating_sub(1);
                        if !row.is_empty() {
                            self.open_rows.satisfiable =
                                self.open_rows.satisfiable.saturating_add(1);
                            self.open_rows.pairs = self.open_rows.pairs.saturating_add(row.len());
                        }
                        *extra = Some(row);
                    }
                }
                Some(cur) => {
                    let mut kept = 0;
                    for i in 0..cur.len() {
                        s.scan_step()?;
                        let l = cur[i];
                        let theirs = class_ex_of[l as usize];
                        let present = if offsets.is_empty() {
                            (theirs != u32::MAX && has_subsumer(ans_ex, theirs)?)
                                || top_low.binary_search(&l).is_ok()
                        } else {
                            keep[offsets[x].saturating_add(i)].1 != u32::MAX
                        };
                        if present {
                            cur[kept] = l;
                            kept += 1;
                        }
                    }
                    self.open_rows.pairs = self
                        .open_rows
                        .pairs
                        .saturating_sub(cur.len().saturating_sub(kept));
                    if kept == 0 && !cur.is_empty() {
                        self.open_rows.satisfiable = self.open_rows.satisfiable.saturating_sub(1);
                    }
                    cur.truncate(kept);
                    if cur.is_empty() {
                        let old = vec_bytes(cur);
                        *cur = Vec::new();
                        self.bytes = self.bytes.saturating_sub(old);
                    }
                }
            }
        }

        let old_et = self.extra_types.as_ref().map_or(0, vec_bytes);
        let new_et = vec_bytes(&next_extra_types);
        self.bytes = self.bytes.saturating_sub(old_et).saturating_add(new_et);
        self.extra_types = Some(next_extra_types);
        self.count += 1;
        Ok(Some(this_unsat))
    }

    fn apart(&self) -> bool {
        self.extra_types.as_ref().is_none_or(|v| !v.is_empty())
    }

    fn small_private_remainder(&self) -> bool {
        !self.broken && !self.apart() && matches!(self.open_work(), (0, 1.., 1..=16, 0))
    }

    fn has_open(&self) -> bool {
        self.count != 0 && (self.open_rows.unsat != 0 || self.open_rows.satisfiable != 0)
    }

    fn open(&self, low: &Taxonomy, rows: &Closure, s: &Scratch<'_>) -> Result<Vec<u32>, Error> {
        let mut open = Vec::new();
        if self.count == 0 {
            return Ok(open);
        }
        for (x, node) in low.nodes().iter().enumerate() {
            let x = x as u32;
            if x == rows.bottom || node.classes.is_empty() {
                continue;
            }
            if self.extras[x as usize]
                .as_ref()
                .is_none_or(|v| !v.is_empty())
            {
                s.push(&mut open, x)?;
            }
        }
        Ok(open)
    }

    /// The lower-bound nodes that the folded bounds still add to some row or to the
    /// types of some individual, sorted.
    fn extra(
        &self,
        low: &Taxonomy,
        rows: &Closure,
        s: &Scratch<'_>,
    ) -> Result<Option<Vec<u32>>, Error> {
        let mut extra = Vec::new();
        for (x, node) in low.nodes().iter().enumerate() {
            let x = x as u32;
            if x == rows.bottom || node.classes.is_empty() {
                continue;
            }
            if let Some(v) = &self.extras[x as usize] {
                for &l in v {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    s.push(&mut extra, l)?;
                }
            }
        }
        if let Some(et) = &self.extra_types {
            for &p in et {
                if !s.spend(1)? {
                    return Ok(None);
                }
                s.push(&mut extra, (p & u32::MAX as u64) as u32)?;
            }
        }
        sort(&mut extra, s.limits)?;
        extra.dedup();
        Ok(Some(extra))
    }

    /// The lower-bound nodes that the folded bounds still add to some row or to the
    /// types of some individual, ordered by descending frequency so high-impact targets
    /// are shunned first.
    fn extra_by_freq(
        &self,
        low: &Taxonomy,
        rows: &Closure,
        s: &Scratch<'_>,
    ) -> Result<Option<Vec<u32>>, Error> {
        let Some(mut all) = self.extra_raw(low, rows, s)? else {
            return Ok(None);
        };
        if all.is_empty() {
            return Ok(Some(all));
        }
        sort(&mut all, s.limits)?;
        let mut counts: Vec<(usize, u32)> = Vec::new();
        let mut i = 0usize;
        while i < all.len() {
            let v = all[i];
            let mut j = i + 1;
            while j < all.len() && all[j] == v {
                j += 1;
            }
            s.push(&mut counts, (j - i, v))?;
            i = j;
        }
        s.meter.free(vec_bytes(&all));
        drop(all);
        counts.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut out = Vec::new();
        for &(_, v) in &counts {
            s.push(&mut out, v)?;
        }
        s.meter.free(vec_bytes(&counts));
        Ok(Some(out))
    }

    fn extra_raw(
        &self,
        low: &Taxonomy,
        rows: &Closure,
        s: &Scratch<'_>,
    ) -> Result<Option<Vec<u32>>, Error> {
        let mut extra = Vec::new();
        for (x, node) in low.nodes().iter().enumerate() {
            let x = x as u32;
            if x == rows.bottom || node.classes.is_empty() {
                continue;
            }
            if let Some(v) = &self.extras[x as usize] {
                for &l in v {
                    if !s.spend(1)? {
                        s.meter.free(vec_bytes(&extra));
                        return Ok(None);
                    }
                    s.push(&mut extra, l)?;
                }
            }
        }
        if let Some(et) = &self.extra_types {
            for &p in et {
                if !s.spend(1)? {
                    s.meter.free(vec_bytes(&extra));
                    return Ok(None);
                }
                s.push(&mut extra, (p & u32::MAX as u64) as u32)?;
            }
        }
        Ok(Some(extra))
    }

    /// The lower-bound nodes that the folded bounds still add to the types of some
    /// individual, sorted.
    fn ind_extra(&self, s: &Scratch<'_>) -> Result<Option<Vec<u32>>, Error> {
        let mut extra = Vec::new();
        if let Some(et) = &self.extra_types {
            for &p in et {
                if !s.spend(1)? {
                    return Ok(None);
                }
                s.push(&mut extra, (p & u32::MAX as u64) as u32)?;
            }
        }
        sort(&mut extra, s.limits)?;
        extra.dedup();
        Ok(Some(extra))
    }

    fn is_unsat_in_all(&self, node: u32) -> bool {
        self.extras[node as usize].is_none()
    }

    /// Summary of remaining open obligations in `cap`:
    /// `(unsat_in_all_nodes, open_sat_nodes, total_extra_class_pairs, extra_types_len)`.
    fn open_work(&self) -> (usize, usize, usize, usize) {
        if self.count == 0 {
            return (usize::MAX, usize::MAX, usize::MAX, usize::MAX);
        }
        (
            self.open_rows.unsat,
            self.open_rows.satisfiable,
            self.open_rows.pairs,
            self.extra_types.as_ref().map_or(0, Vec::len),
        )
    }

    fn tiny_class_ledger(&self) -> bool {
        !self.broken && !self.apart() && matches!(self.open_work(), (0, _, 1..=3, 0))
    }

    /// Counted splits and exact settlement must agree even when compatible
    /// masks finish before the ordinary eight-fold handoff.
    fn tableau_remainder(&self) -> bool {
        (self.exhausted_targets || self.split >= 8) && self.tiny_class_ledger()
    }

    fn small_class_remainder(&self, counted: bool, moved_unions: bool) -> bool {
        if counted {
            moved_unions && self.tableau_remainder()
        } else {
            self.split >= 4 && self.tiny_class_ledger()
        }
    }

    fn targets_exhausted(&self, tried: &[u64], s: &Scratch<'_>) -> Result<bool, ScanStop> {
        for row in &self.extras {
            s.scan_step()?;
            if let Some(row) = row {
                for &id in row {
                    s.scan_step()?;
                    if !split::shunned(tried, id) {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    fn free(&mut self, meter: &Meter<'_>) {
        self.extras = Vec::new();
        self.extra_types = None;
        self.count = 0;
        if self.bytes == 0 {
            return;
        }
        meter.free(self.bytes);
        self.bytes = 0;
    }
}

fn top(p: &ObjectPropertyExpression) -> bool {
    p.named().as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY
}

/// Keep one cancellation interval across rows, entities and any second pass
/// over class expressions or individuals, including short lists.
struct TerminologyScan<'a> {
    limits: &'a Limits,
    steps: usize,
}

impl TerminologyScan<'_> {
    fn sort_unique<T: Ord + Copy>(&mut self, values: &mut Vec<T>) -> Result<(), Error> {
        super::dl_rules::sort_polled_keys(values, &mut |_| self.step())?;
        let mut end = 0;
        for i in 0..values.len() {
            self.step()?;
            if end == 0 || values[i] != values[end - 1] {
                values[end] = values[i];
                end += 1;
            }
        }
        values.truncate(end);
        Ok(())
    }

    fn step(&mut self) -> Result<(), Error> {
        if self.steps.is_multiple_of(32) {
            poll(self.limits)?;
        }
        self.steps += 1;
        Ok(())
    }
}

/// A cheap routing hint for repeated exact restrictions or paired counts.
/// General recognition and proof remain with the split planner.
pub(super) fn prefers_split(rows: &[&K], limits: &Limits) -> Result<bool, Error> {
    fn pair(c: &C) -> bool {
        let C::ObjectIntersectionOf(xs) = c else {
            return false;
        };
        xs.len() == 2
            && matches!((xs.first(), xs.last()),
            (Some(C::ObjectMinCardinality(2..=8, r, _)), Some(C::ObjectMaxCardinality(2..=8, s, _)))
            | (Some(C::ObjectMaxCardinality(2..=8, r, _)), Some(C::ObjectMinCardinality(2..=8, s, _))) if r == s)
    }
    let mut scan = TerminologyScan { limits, steps: 0 };
    let mut counts = 0;
    for &ax in rows {
        scan.step()?;
        match ax {
            K::SubClassOf(_, C::ObjectExactCardinality(2..=8, ..)) => counts += 1,
            K::EquivalentClasses(es) if es.len() == 2 => {
                'operands: for e in es {
                    scan.step()?;
                    if pair(e) {
                        counts += 1;
                        break;
                    }
                    if let C::ObjectIntersectionOf(xs) = e {
                        for x in xs {
                            scan.step()?;
                            if pair(x) {
                                counts += 1;
                                break 'operands;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        if counts >= 8 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a disjoint union of two interpretations moves the extension of `e` on each
/// part only as the position allows, for its restrictions over the top object property:
/// in a positive position an element of a part that has `e` in the part has it in the
/// union, and in a negative one an element that has `e` in the union has it in the part.
/// The top object property relates every two elements of the union, so an existential or
/// an at-least restriction over it only gains elements and a universal or an at-most
/// restriction over it only loses them. `false` past the bound on nodes.
fn top_kept(
    e: &C,
    pos: bool,
    left: &mut usize,
    scan: &mut TerminologyScan<'_>,
) -> Result<bool, Error> {
    scan.step()?;
    #[cfg(test)]
    tests::SECONDARY_VISITS.set(tests::SECONDARY_VISITS.get() + 1);
    let Some(rest) = left.checked_sub(1) else {
        return Ok(false);
    };
    *left = rest;
    let mut filler = |f: &Option<Box<C>>, pos| {
        f.as_ref()
            .map_or(Ok(true), |f| top_kept(f, pos, left, scan))
    };
    Ok(match e {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for c in cs {
                if !top_kept(c, pos, left, scan)? {
                    return Ok(false);
                }
            }
            true
        }
        C::ObjectComplementOf(c) => top_kept(c, !pos, left, scan)?,
        C::ObjectSomeValuesFrom(p, f) => (pos || !top(p)) && top_kept(f, pos, left, scan)?,
        C::ObjectAllValuesFrom(p, f) => (!pos || !top(p)) && top_kept(f, pos, left, scan)?,
        C::ObjectHasValue(p, _) => pos || !top(p),
        C::ObjectHasSelf(p) => !top(p),
        C::ObjectMinCardinality(_, p, f) => (pos || !top(p)) && filler(f, pos)?,
        C::ObjectMaxCardinality(_, p, f) => (!pos || !top(p)) && filler(f, !pos)?,
        C::ObjectExactCardinality(_, p, f) => !top(p) && filler(f, true)? && filler(f, false)?,
        _ => true,
    })
}

/// Whether an axiom that holds the top object property holds in a disjoint union of two
/// interpretations whenever it holds in both: each of its restrictions over that property
/// stands where [`top_kept`] allows it. An inclusion of a property in the top object
/// property and a declaration hold everywhere. An axiom of another form does not pass.
fn union_keeps(ax: &K, scan: &mut TerminologyScan<'_>) -> Result<bool, Error> {
    scan.step()?;
    let mut left = EXPR_NODES;
    let mut kept = |c: &C, pos| top_kept(c, pos, &mut left, scan);
    Ok(match ax {
        K::SubClassOf(l, r) => kept(l, false)? && kept(r, true)?,
        K::EquivalentClasses(cs) => {
            for c in cs {
                if !kept(c, false)? || !kept(c, true)? {
                    return Ok(false);
                }
            }
            true
        }
        K::DisjointClasses(cs) => {
            for c in cs {
                if !kept(c, false)? {
                    return Ok(false);
                }
            }
            true
        }
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => !top(p) && kept(c, true)?,
        K::DataPropertyDomain(_, c) | K::ClassAssertion(c, _) => kept(c, true)?,
        K::SubObjectPropertyOf(_, sup) => top(sup),
        // a declaration states nothing of an interpretation
        K::Declaration(_) => true,
        _ => false,
    })
}

/// Whether an expression holds a self restriction. `true` past the bound on nodes.
fn selfs(e: &C, left: &mut usize) -> bool {
    let Some(rest) = left.checked_sub(1) else {
        return true;
    };
    *left = rest;
    match e {
        C::ObjectHasSelf(_) => true,
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => cs.iter().any(|c| selfs(c, left)),
        C::ObjectComplementOf(f) | C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
            selfs(f, left)
        }
        C::ObjectMinCardinality(_, _, Some(f))
        | C::ObjectMaxCardinality(_, _, Some(f))
        | C::ObjectExactCardinality(_, _, Some(f)) => selfs(f, left),
        _ => false,
    }
}

/// Whether an axiom states a reflexive property or holds a self restriction, which Tier
/// D takes only in a rooted run.
fn diagonals(ax: &K) -> bool {
    let mut left = EXPR_NODES;
    match ax {
        K::ReflexiveObjectProperty(_) => true,
        K::SubClassOf(l, r) => selfs(l, &mut left) || selfs(r, &mut left),
        K::EquivalentClasses(cs) => cs.iter().any(|c| selfs(c, &mut left)),
        K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => cs.iter().any(|c| selfs(c, &mut left)),
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c)
        | K::HasKey(c, ..) => selfs(c, &mut left),
        _ => false,
    }
}

fn mentions_individual(ax: &K) -> bool {
    visit_axiom_entities(ax, &mut |e| match e {
        EntityRef::NamedIndividual(_) | EntityRef::AnonymousIndividual => Err(()),
        _ => Ok(()),
    })
    .is_err()
}

fn assertion(ax: &K) -> bool {
    matches!(
        ax,
        K::ClassAssertion(..)
            | K::ObjectPropertyAssertion(..)
            | K::NegativeObjectPropertyAssertion(..)
            | K::DataPropertyAssertion(..)
            | K::NegativeDataPropertyAssertion(..)
            | K::SameIndividual(_)
            | K::DifferentIndividuals(_)
            | K::HasKey(..)
            | K::Declaration(Entity::NamedIndividual(_))
    )
}

/// An inclusion of an enumeration in a class, which states a type of each member as
/// assertions do. In a disjoint union of two interpretations with the individuals on
/// one part, the enumeration is empty on the other part and the inclusion holds there.
fn members_typed(ax: &K) -> bool {
    matches!(ax, K::SubClassOf(C::ObjectOneOf(_), _))
}

/// The class and the enumeration of an equivalence of the two.
fn enumerated(ax: &K) -> Option<(&C, &C)> {
    let K::EquivalentClasses(cs) = ax else {
        return None;
    };
    if cs.len() != 2 {
        return None;
    }
    let mut it = cs.iter();
    match (it.next()?, it.next()?) {
        (members @ C::ObjectOneOf(_), class) | (class, members @ C::ObjectOneOf(_))
            if !matches!(class, C::ObjectOneOf(_)) =>
        {
            Some((class, members))
        }
        _ => None,
    }
}

/// What a call spent, for the statistics of the run that keeps or drops its answer.
#[derive(Default)]
pub(super) struct Effort {
    probes: Option<super::definition_projection::Probes>,
    /// Row work spent across the assigned attempt and its ordinary retry.
    row_work: usize,
    tableau_work: Cell<usize>,
    batch_work: Cell<usize>,
    /// the complete runs of components that the call started
    pub(super) runs: usize,
    /// the classes whose rows the module's run of Tier D settled
    pub(super) settled: usize,
    /// the guarded upper bounds that the answer used
    pub(super) guarded: usize,
    /// the split upper bounds that the answer used
    pub(super) split: usize,
    /// the tests of the tableau that settled the classes left
    pub(super) tableau: usize,
}

struct HeldVec<'m, T> {
    meter: &'m Meter<'m>,
    vec: Vec<T>,
    bytes: usize,
}
impl<'m, T> HeldVec<'m, T> {
    fn new(meter: &'m Meter<'m>, vec: Vec<T>) -> Self {
        let bytes = vec_bytes(&vec);
        HeldVec { meter, vec, bytes }
    }
    fn into_vec(mut self) -> Vec<T> {
        self.bytes = 0;
        std::mem::take(&mut self.vec)
    }
}
impl<T> Drop for HeldVec<'_, T> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.meter.free(self.bytes);
            self.bytes = 0;
        }
    }
}

impl<T> std::ops::Deref for HeldVec<'_, T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.vec
    }
}

type SplitModule<'a, 'm> = (HeldVec<'m, &'a K>, MeteredAxioms<'m>);

/// Declare known top classes beside the open sources so that a narrowed
/// run starts their rows too. The locality signature itself is unchanged.
fn declare_split_top(
    names: &mut MeteredAxioms<'_>,
    low: &Taxonomy,
    scan: &mut TerminologyScan<'_>,
    s: &Scratch<'_>,
) -> Result<(), Error> {
    for c in &low.top().classes {
        scan.step()?;
        let mut tmp = Held::new(s.meter);
        tmp.grow(c.as_str().len(), s)?;
        names.push(K::Declaration(Entity::Class(c.clone())), s)?;
    }
    Ok(())
}

/// A split upper can only remove candidates from an earlier fold. Its bottom
/// module needs the open sources, their probes and the consistency probe.
/// Each model extends to the marked terminology by making omitted names
/// empty. No omitted class can subsume a satisfiable source. Closed rows
/// stay closed under intersection.
///
/// The caller first proves consistency and settles all individual types.
/// For a terminology preserved by disjoint union, the
/// split witness construction can start from the query alone. Join the
/// resulting countermodel to the previously certified model of the input,
/// keeping all individuals on the latter side. This preserves the input
/// assertions and keys, so no ABox is needed for the remaining rows.
/// If individuals also occur in named enumerations, their classes must
/// be empty on the new component. Require that explicitly. Inclusions
/// from an enumeration hold vacuously there.
///
/// Declare each open source even when all its axioms were local.
fn open_split_module<'a, 'm>(
    marked: &'a split::Marked<'_>,
    enumerations: &[&Class],
    cap: &Cap,
    low: &Taxonomy,
    s: &Scratch<'m>,
) -> Result<Option<SplitModule<'a, 'm>>, Error> {
    if cap.count == 0 || cap.apart() || low.nodes().len() < 1024 {
        return Ok(None);
    }
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    let mut held = Held::new(s.meter);
    let mut given = Vec::new();
    held.reserve_vec(&mut given, marked.kept.len() + marked.owned.len(), s)?;
    for ax in marked.kept.iter().copied().chain(marked.owned.iter()) {
        scan.step()?;
        if !assertion(ax) && !members_typed(ax) && enumerated(ax).is_none() {
            given.push(ax);
        }
    }
    let mut probes = Vec::new();
    let mut seeds = Vec::new();
    let mut names = MeteredAxioms::new(s.meter);
    for &c in enumerations {
        scan.step()?;
        let mut tmp = Held::new(s.meter);
        tmp.grow(
            c.as_str()
                .len()
                .saturating_add(crate::vocab::OWL_NOTHING.len()),
            s,
        )?;
        names.push(K::SubClassOf(C::Class(c.clone()), nothing()), s)?;
    }
    let mut seed_probe = |iri: &str| -> Result<(), Error> {
        held.grow((guarded::OURS.len() + 2 + iri.len()).saturating_mul(3), s)?;
        held.push_vec(&mut probes, guarded::probe(iri), s)
    };
    seed_probe(crate::vocab::OWL_THING)?;
    let mut seed_held = Held::new(s.meter);
    for (i, node) in low.nodes().iter().enumerate() {
        scan.step()?;
        let Some(c) = node.classes.first() else {
            continue;
        };
        if cap.extras[i].as_ref().is_none_or(|v| !v.is_empty()) {
            seed_probe(c.as_str())?;
            seed_held.push_vec(&mut seeds, c.as_str(), s)?;
            let mut tmp = Held::new(s.meter);
            tmp.grow(c.as_str().len(), s)?;
            names.push(K::Declaration(Entity::Class(c.clone())), s)?;
        }
    }
    declare_split_top(&mut names, low, &mut scan, s)?;
    for probe in &probes {
        scan.step()?;
        seed_held.push_vec(&mut seeds, probe.as_str(), s)?;
    }
    let stopped = OnceCell::new();
    let stop = || record_stop(s.limits, &stopped);
    match crate::transform::bottom_module_iris_refs(&given, &seeds, &stop, s.meter) {
        Ok(Some(rows)) => Ok(Some((HeldVec::new(s.meter, rows), names))),
        Ok(None) | Err(Stopped::Memory) => Ok(None),
        Err(Stopped::Caller) => Err(stopped.into_inner().unwrap_or(Error::Cancelled)),
    }
}

/// Extracts a sound bottom-locality module for the open classes of `cap` from a
/// pre-indexed invariant `base_loc` plus the small per-pick `picked_kept`/`picked_owned`
/// axioms, avoiding rebuilding `LocalityIndex` over the entire ontology on every split.
#[allow(clippy::too_many_arguments)]
fn open_split_module_cached<'a, 'b: 'a, 'm>(
    base_loc: &bottom::Index<'b, '_>,
    groups: Option<&mut split::Groups<'_, '_>>,
    generated: &'a mut MeteredAxioms<'m>,
    picked_kept: &[&'a K],
    picked_owned: &'a [K],
    enumerations: &[&Class],
    cap: &Cap,
    low: &Taxonomy,
    s: &Scratch<'m>,
) -> Result<Option<SplitModule<'a, 'm>>, Error> {
    if cap.count == 0 || cap.apart() || low.nodes().len() < 1024 {
        return Ok(None);
    }
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    let mut held = Held::new(s.meter);
    let mut picked_given: Vec<&'a K> = Vec::new();
    held.reserve_vec(&mut picked_given, picked_kept.len() + picked_owned.len(), s)?;
    for ax in picked_kept.iter().copied().chain(picked_owned.iter()) {
        scan.step()?;
        if !assertion(ax) && !members_typed(ax) && enumerated(ax).is_none() {
            picked_given.push(ax);
        }
    }
    let mut probes = Vec::new();
    let mut seeds = Vec::new();
    let mut names = MeteredAxioms::new(s.meter);
    for &c in enumerations {
        scan.step()?;
        let mut tmp = Held::new(s.meter);
        tmp.grow(
            c.as_str()
                .len()
                .saturating_add(crate::vocab::OWL_NOTHING.len()),
            s,
        )?;
        names.push(K::SubClassOf(C::Class(c.clone()), nothing()), s)?;
    }
    let mut seed_probe = |iri: &str| -> Result<(), Error> {
        held.grow((guarded::OURS.len() + 2 + iri.len()).saturating_mul(3), s)?;
        held.push_vec(&mut probes, guarded::probe(iri), s)
    };
    seed_probe(crate::vocab::OWL_THING)?;
    let mut seed_held = Held::new(s.meter);
    for (i, node) in low.nodes().iter().enumerate() {
        scan.step()?;
        let Some(c) = node.classes.first() else {
            continue;
        };
        if cap.extras[i].as_ref().is_none_or(|v| !v.is_empty()) {
            seed_probe(c.as_str())?;
            seed_held.push_vec(&mut seeds, c.as_str(), s)?;
            let mut tmp = Held::new(s.meter);
            tmp.grow(c.as_str().len(), s)?;
            names.push(K::Declaration(Entity::Class(c.clone())), s)?;
        }
    }
    declare_split_top(&mut names, low, &mut scan, s)?;
    for probe in &probes {
        scan.step()?;
        seed_held.push_vec(&mut seeds, probe.as_str(), s)?;
    }

    let Some(rows) = ScanStop::finish(bottom::extract(
        base_loc,
        &picked_given,
        &seeds,
        groups,
        generated,
        s,
    ))?
    else {
        return Ok(None);
    };
    // After every open source has a satisfiable witness, intersection
    // can only ask about the targets still in its row. A star module
    // preserves these particular subsumptions, including those from
    // probes. Unlike bottom locality it cannot answer arbitrary new
    // targets. Keep enumeration constraints on the bottom-only path.
    if enumerations.is_empty() && rows.len() >= 10_000 && cap.open_work().0 == 0 {
        for extra in &cap.extras {
            scan.step()?;
            let Some(targets) = extra else { continue };
            for &y in targets {
                scan.step()?;
                for c in &low.node(y as usize).classes {
                    scan.step()?;
                    seed_held.push_vec(&mut seeds, c.as_str(), s)?;
                }
            }
        }
        match bottom::star(&rows, &seeds, s) {
            Ok(sm) => return Ok(Some((sm, names))),
            Err(ScanStop::Caller(Error::Memory { .. })) => (),
            Err(ScanStop::Caller(e)) => return Err(e),
            Err(ScanStop::Over) => return Ok(None),
        }
        // If the dense index was refused, retain the existing metered
        // extraction and its bottom-only fallback.
        let stopped = OnceCell::new();
        let stop = || record_stop(s.limits, &stopped);
        match crate::transform::star_module_iris_refs(&rows, &seeds, &stop, s.meter) {
            Ok(Some(sm)) => {
                return Ok(Some((HeldVec::new(s.meter, sm), names)));
            }
            Ok(None) | Err(Stopped::Memory) => (),
            Err(Stopped::Caller) => return Err(stopped.into_inner().unwrap_or(Error::Cancelled)),
        }
    }
    Ok(Some((rows, names)))
}

/// Row exhaustion declines the optional proof. A caller stop must propagate.
#[derive(Debug)]
enum ScanStop {
    Over,
    Caller(Error),
}

impl From<Error> for ScanStop {
    fn from(error: Error) -> Self {
        Self::Caller(error)
    }
}

impl ScanStop {
    fn finish<T>(result: Result<T, Self>) -> Result<Option<T>, Error> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(Self::Over) => Ok(None),
            Err(Self::Caller(error)) => Err(error),
        }
    }
}

impl Scratch<'_> {
    /// Keep the same cadence across short axioms, nested loops and tableau scans.
    fn scan_step(&self) -> Result<(), ScanStop> {
        if self.spend_with_poll_interval(1, 32)? {
            Ok(())
        } else {
            Err(ScanStop::Over)
        }
    }

    /// The steps of `n` entries that a scan reads before it asks again.
    fn scan_steps(&self, n: usize) -> Result<(), ScanStop> {
        if self.spend_with_poll_interval(n, 32)? {
            Ok(())
        } else {
            Err(ScanStop::Over)
        }
    }

    fn scan_any<T>(
        &self,
        xs: impl IntoIterator<Item = T>,
        mut test: impl FnMut(T) -> Result<bool, ScanStop>,
    ) -> Result<bool, ScanStop> {
        for x in xs {
            self.scan_step()?;
            if test(x)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Visits nested class expressions without allocating an uncharged traversal stack.
    fn expr_any<'a>(
        &self,
        root: &'a C,
        mut test: impl FnMut(&'a C) -> Result<bool, ScanStop>,
    ) -> Result<bool, ScanStop> {
        let mut held = Held::new(self.meter);
        let mut stack = Vec::new();
        let mut current = Some(root);
        while let Some(e) = current {
            self.scan_step()?;
            if test(e)? {
                return Ok(true);
            }
            match e {
                C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                    for c in cs {
                        self.scan_step()?;
                        held.push_vec(&mut stack, c, self)?;
                    }
                }
                C::ObjectComplementOf(c)
                | C::ObjectSomeValuesFrom(_, c)
                | C::ObjectAllValuesFrom(_, c)
                | C::ObjectMinCardinality(_, _, Some(c))
                | C::ObjectMaxCardinality(_, _, Some(c))
                | C::ObjectExactCardinality(_, _, Some(c)) => {
                    current = Some(c);
                    continue;
                }
                _ => {}
            }
            current = stack.pop();
        }
        Ok(false)
    }
}

/// Maxima and exact bounds also need the successor of the bound for their negation.
fn has_large_object_cardinality(triggers: &[&K], s: &Scratch<'_>) -> Result<bool, ScanStop> {
    let large = |root| {
        s.expr_any(root, |e| {
            Ok(match e {
                C::ObjectMinCardinality(n, ..) => *n > tableau::LEAST,
                C::ObjectMaxCardinality(n, ..) | C::ObjectExactCardinality(n, ..) => {
                    *n >= tableau::LEAST
                }
                _ => false,
            })
        })
    };
    s.scan_any(triggers, |&ax| match ax {
        K::SubClassOf(l, r) => Ok(large(l)? || large(r)?),
        K::EquivalentClasses(cs) => s.scan_any(cs, large),
        K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => s.scan_any(cs.as_slice(), large),
        K::ObjectPropertyDomain(_, c)
        | K::ObjectPropertyRange(_, c)
        | K::DataPropertyDomain(_, c)
        | K::ClassAssertion(c, _) => large(c),
        _ => Ok(false),
    })
}

/// Prunes disconnected ABox assertions from a consistent bottom module `module` when
/// deciding purely TBox subsumptions (`C ⊑ D`, `⊤ ⊑ D`).
///
/// Soundness: assumes `module` is a subset of a consistent ontology (`cap.count > 0`) and
/// contains no `ObjectOneOf`, `HasKey`, `ReflexiveObjectProperty`, `owl:topObjectProperty`,
/// or `owl:topDataProperty`. Let `keep_inds` be the ABox connected component of all
/// individuals mentioned in `ObjectHasValue` inside `module`'s TBox, and `drop_abox` be
/// all ABox assertions whose individuals lie outside `keep_inds`. We compute the
/// bottom-locality closure `(active_classes, active_props, active_dprops)` of `drop_abox`
/// against `module`'s TBox; if no triggered TBox axiom mentions any individual
/// (`ObjectHasValue` / `ObjectOneOf`), then every non-triggered TBox axiom is bottom-local
/// to `active_*`, so a model `I1` of `module \ drop_abox` and a bottom-restricted model
/// `I2'` of `module` combine by disjoint union `I1 ⊎ I2'` into a model of all of `module`
/// preserving every TBox counterexample `e ∈ (C ⊓ ¬D)^I1`.
///
/// Returns `Ok(Some(pruned))` when at least one ABox assertion was soundly removed, or
/// `Ok(None)` when no pruning applies.
fn prune_disconnected_abox<'a, 'm>(
    module: &[&'a K],
    s: &Scratch<'m>,
) -> Result<Option<HeldVec<'m, &'a K>>, Error> {
    let mark = s.meter.mark();
    let result = ScanStop::finish(prune_disconnected_abox_inner(module, s)).map(Option::flatten);
    let retained = result
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map_or(0, vec_bytes);
    s.meter.settle(mark, 0, retained);
    result.map(|out| out.map(|v| HeldVec::new(s.meter, v)))
}

fn prune_disconnected_abox_inner<'a>(
    module: &[&'a K],
    s: &Scratch<'_>,
) -> Result<Option<Vec<&'a K>>, ScanStop> {
    use crate::vocab::{OWL_NOTHING, OWL_THING, OWL_TOP_DATA_PROPERTY, OWL_TOP_OBJECT_PROPERTY};

    let is_top_op = |p: &ObjectPropertyExpression| p.named().as_str() == OWL_TOP_OBJECT_PROPERTY;
    let is_top_dp = |p: &DataProperty| p.as_str() == OWL_TOP_DATA_PROPERTY;
    let mut keep_inds = FxHashSet::default();
    let mut bfs = Vec::new();
    let mut adj: FxHashMap<&'a Individual, Vec<&'a Individual>> = FxHashMap::default();
    let mut abox_idxs = Vec::new();
    let mut tbox_idxs = Vec::new();

    let connect = |adj: &mut FxHashMap<&'a Individual, Vec<&'a Individual>>, a, b| {
        s.push(s.hash_map_entry(adj, a)?, b)?;
        s.push(s.hash_map_entry(adj, b)?, a)
    };
    // A value restriction in an assertion connects its subject to the target even
    // under other constructors. In the terminology its target seeds the traversal.
    let mut unsafe_expr =
        |root: &'a C,
         subject: Option<&'a Individual>,
         adj: &mut FxHashMap<&'a Individual, Vec<&'a Individual>>| {
            s.expr_any(root, |e| {
                Ok(match e {
                    C::ObjectOneOf(_) => true,
                    C::ObjectHasValue(p, ind) => {
                        if let Some(a) = subject {
                            connect(adj, a, ind)?;
                        } else if s.hash_set_insert(&mut keep_inds, ind)? {
                            s.push(&mut bfs, ind)?;
                        }
                        is_top_op(p)
                    }
                    C::ObjectSomeValuesFrom(p, _)
                    | C::ObjectAllValuesFrom(p, _)
                    | C::ObjectMinCardinality(_, p, _)
                    | C::ObjectMaxCardinality(_, p, _)
                    | C::ObjectExactCardinality(_, p, _)
                    | C::ObjectHasSelf(p) => is_top_op(p),
                    C::DataSomeValuesFrom(dps, _) | C::DataAllValuesFrom(dps, _) => {
                        s.scan_any(dps, |p| Ok(is_top_dp(p)))?
                    }
                    C::DataHasValue(dp, _)
                    | C::DataMinCardinality(_, dp, _)
                    | C::DataMaxCardinality(_, dp, _)
                    | C::DataExactCardinality(_, dp, _) => is_top_dp(dp),
                    _ => false,
                })
            })
        };

    for (idx, &ax) in module.iter().enumerate() {
        s.scan_step()?;
        match ax {
            K::ClassAssertion(c, subject) => {
                if unsafe_expr(c, Some(subject), &mut adj)? {
                    return Ok(None);
                }
                s.push(&mut abox_idxs, idx)?;
            }
            K::ObjectPropertyAssertion(p, a, b) | K::NegativeObjectPropertyAssertion(p, a, b) => {
                if is_top_op(p) {
                    return Ok(None);
                }
                connect(&mut adj, a, b)?;
                s.push(&mut abox_idxs, idx)?;
            }
            K::DataPropertyAssertion(dp, _, _) | K::NegativeDataPropertyAssertion(dp, _, _) => {
                if is_top_dp(dp) {
                    return Ok(None);
                }
                s.push(&mut abox_idxs, idx)?;
            }
            K::SameIndividual(inds) => {
                let mut it = inds.iter();
                if let Some(first) = it.next() {
                    for other in it {
                        s.scan_step()?;
                        connect(&mut adj, first, other)?;
                    }
                }
                s.push(&mut abox_idxs, idx)?;
            }
            K::DifferentIndividuals(inds) => {
                let mut it = inds.iter();
                if let Some(first) = it.next() {
                    for other in it {
                        s.scan_step()?;
                        connect(&mut adj, first, other)?;
                    }
                }
                s.push(&mut abox_idxs, idx)?;
            }
            K::SubClassOf(l, r) => {
                if unsafe_expr(l, None, &mut adj)? || unsafe_expr(r, None, &mut adj)? {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    if unsafe_expr(c, None, &mut adj)? {
                        return Ok(None);
                    }
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::DisjointClasses(cs) => {
                for c in cs.as_slice() {
                    if unsafe_expr(c, None, &mut adj)? {
                        return Ok(None);
                    }
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                if is_top_op(p) || unsafe_expr(c, None, &mut adj)? {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::SubObjectPropertyOf(sub, sup) => {
                if is_top_op(sup) {
                    return Ok(None);
                }
                match sub {
                    SubObjectPropertyExpression::Expression(p) => {
                        if is_top_op(p) {
                            return Ok(None);
                        }
                    }
                    SubObjectPropertyExpression::Chain(ch) => {
                        if s.scan_any(ch, |p| Ok(is_top_op(p)))? {
                            return Ok(None);
                        }
                    }
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::EquivalentObjectProperties(ps) => {
                if s.scan_any(ps, |p| Ok(is_top_op(p)))? {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::DisjointObjectProperties(ps) => {
                if s.scan_any(ps, |p| Ok(is_top_op(p)))? {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::InverseObjectProperties(a, b) => {
                if is_top_op(a) || is_top_op(b) {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::FunctionalObjectProperty(p)
            | K::InverseFunctionalObjectProperty(p)
            | K::SymmetricObjectProperty(p)
            | K::AsymmetricObjectProperty(p)
            | K::TransitiveObjectProperty(p)
            | K::IrreflexiveObjectProperty(p) => {
                if is_top_op(p) {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::DataPropertyDomain(dp, c) => {
                if is_top_dp(dp) || unsafe_expr(c, None, &mut adj)? {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::DataPropertyRange(dp, _) | K::FunctionalDataProperty(dp) => {
                if is_top_dp(dp) {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::SubDataPropertyOf(a, b) => {
                if is_top_dp(a) || is_top_dp(b) {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::EquivalentDataProperties(ds) => {
                if s.scan_any(ds, |p| Ok(is_top_dp(p)))? {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::DisjointDataProperties(ds) => {
                if s.scan_any(ds, |p| Ok(is_top_dp(p)))? {
                    return Ok(None);
                }
                s.push(&mut tbox_idxs, idx)?;
            }
            K::DatatypeDefinition(..) | K::Declaration(_) => {}
            K::ReflexiveObjectProperty(_) | K::DisjointUnion(..) | K::HasKey(..) => {
                return Ok(None);
            }
            _ => {}
        }
    }

    if abox_idxs.is_empty() {
        return Ok(None);
    }

    // Follow every assertion edge from the individuals named by the terminology.
    while let Some(u) = bfs.pop() {
        s.scan_step()?;
        if let Some(nbrs) = adj.get(u) {
            for &v in nbrs {
                s.scan_step()?;
                if s.hash_set_insert(&mut keep_inds, v)? {
                    s.push(&mut bfs, v)?;
                }
            }
        }
    }

    // Partition ABox axioms into kept vs candidate-drop.
    s.grow(module.len())?;
    let mut drop_mask = vec![false; module.len()];
    let mut drop_count = 0usize;
    let mut active_classes: FxHashSet<&'a str> = FxHashSet::default();
    let mut active_props: FxHashSet<&'a str> = FxHashSet::default();
    let mut active_dprops: FxHashSet<&'a str> = FxHashSet::default();

    let add_expr_syms = |root: &'a C,
                         ac: &mut FxHashSet<&'a str>,
                         ap: &mut FxHashSet<&'a str>,
                         ad: &mut FxHashSet<&'a str>| {
        let rejected = s.expr_any(root, |e| {
            match e {
                C::Class(c) => {
                    let iri = c.as_str();
                    if iri != OWL_THING && iri != OWL_NOTHING {
                        s.hash_set_insert(ac, iri)?;
                    }
                }
                C::ObjectOneOf(_) | C::ObjectHasValue(..) => return Ok(true),
                C::ObjectSomeValuesFrom(p, _)
                | C::ObjectAllValuesFrom(p, _)
                | C::ObjectMinCardinality(_, p, _)
                | C::ObjectMaxCardinality(_, p, _)
                | C::ObjectExactCardinality(_, p, _)
                | C::ObjectHasSelf(p) => {
                    s.hash_set_insert(ap, p.named().as_str())?;
                }
                C::DataSomeValuesFrom(dps, _) | C::DataAllValuesFrom(dps, _) => {
                    for dp in dps {
                        s.scan_step()?;
                        s.hash_set_insert(ad, dp.as_str())?;
                    }
                }
                C::DataHasValue(dp, _)
                | C::DataMinCardinality(_, dp, _)
                | C::DataMaxCardinality(_, dp, _)
                | C::DataExactCardinality(_, dp, _) => {
                    s.hash_set_insert(ad, dp.as_str())?;
                }
                _ => {}
            }
            Ok(false)
        })?;
        Ok::<_, ScanStop>(!rejected)
    };

    for &idx in &abox_idxs {
        s.scan_step()?;
        let ax = module[idx];
        let touches_keep = match ax {
            K::ClassAssertion(_, a)
            | K::DataPropertyAssertion(_, a, _)
            | K::NegativeDataPropertyAssertion(_, a, _) => keep_inds.contains(a),
            K::ObjectPropertyAssertion(_, a, b) | K::NegativeObjectPropertyAssertion(_, a, b) => {
                keep_inds.contains(a) || keep_inds.contains(b)
            }
            // All members are connected to the first by construction.
            K::SameIndividual(inds) => inds.iter().next().is_some_and(|i| keep_inds.contains(i)),
            K::DifferentIndividuals(inds) => {
                inds.iter().next().is_some_and(|i| keep_inds.contains(i))
            }
            _ => true,
        };
        if touches_keep {
            continue;
        }
        match ax {
            K::ClassAssertion(c, _) => {
                if !add_expr_syms(
                    c,
                    &mut active_classes,
                    &mut active_props,
                    &mut active_dprops,
                )? {
                    return Ok(None);
                }
            }
            K::ObjectPropertyAssertion(p, _, _) | K::NegativeObjectPropertyAssertion(p, _, _) => {
                s.hash_set_insert(&mut active_props, p.named().as_str())?;
            }
            K::DataPropertyAssertion(dp, _, _) | K::NegativeDataPropertyAssertion(dp, _, _) => {
                s.hash_set_insert(&mut active_dprops, dp.as_str())?;
            }
            K::SameIndividual(_) | K::DifferentIndividuals(_) => {}
            _ => continue,
        }
        drop_mask[idx] = true;
        drop_count += 1;
    }

    if drop_count == 0 {
        return Ok(None);
    }

    // Bottom-locality emptiness test under setting all symbols outside `active_*` to `∅`.
    fn expr_is_bot_empty(
        e: &C,
        ac: &FxHashSet<&str>,
        ap: &FxHashSet<&str>,
        ad: &FxHashSet<&str>,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        s.scan_step()?;
        Ok(match e {
            C::Class(c) => {
                let s = c.as_str();
                s == OWL_NOTHING || (s != OWL_THING && !ac.contains(s))
            }
            C::ObjectIntersectionOf(cs) => {
                s.scan_any(cs, |c| expr_is_bot_empty(c, ac, ap, ad, s))?
            }
            C::ObjectUnionOf(cs) => {
                !s.scan_any(cs, |c| Ok(!expr_is_bot_empty(c, ac, ap, ad, s)?))?
            }
            C::ObjectSomeValuesFrom(p, f) => {
                !ap.contains(p.named().as_str()) || expr_is_bot_empty(f, ac, ap, ad, s)?
            }
            C::ObjectMinCardinality(n, p, f) | C::ObjectExactCardinality(n, p, f) if *n > 0 => {
                !ap.contains(p.named().as_str())
                    || match f {
                        Some(f) => expr_is_bot_empty(f, ac, ap, ad, s)?,
                        None => false,
                    }
            }
            C::ObjectHasSelf(p) | C::ObjectHasValue(p, _) => !ap.contains(p.named().as_str()),
            C::DataSomeValuesFrom(dps, _) => s.scan_any(dps, |dp| Ok(!ad.contains(dp.as_str())))?,
            C::DataHasValue(dp, _) => !ad.contains(dp.as_str()),
            C::DataMinCardinality(n, dp, _) | C::DataExactCardinality(n, dp, _) if *n > 0 => {
                !ad.contains(dp.as_str())
            }
            _ => false,
        })
    }

    // Fixpoint: trigger every TBox axiom not bottom-local to `active_*`; bail if any
    // triggered axiom mentions a nominal (`ObjectHasValue` / `ObjectOneOf`).
    s.grow(tbox_idxs.len())?;
    let mut triggered = vec![false; tbox_idxs.len()];
    loop {
        let mut changed = false;
        for (ti, &idx) in tbox_idxs.iter().enumerate() {
            s.scan_step()?;
            if triggered[ti] {
                continue;
            }
            let ax = module[idx];
            match ax {
                K::SubClassOf(l, r) => {
                    if expr_is_bot_empty(l, &active_classes, &active_props, &active_dprops, s)? {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    if !add_expr_syms(
                        l,
                        &mut active_classes,
                        &mut active_props,
                        &mut active_dprops,
                    )? || !add_expr_syms(
                        r,
                        &mut active_classes,
                        &mut active_props,
                        &mut active_dprops,
                    )? {
                        return Ok(None);
                    }
                }
                K::EquivalentClasses(cs) => {
                    if !s.scan_any(cs, |c| {
                        Ok(!expr_is_bot_empty(
                            c,
                            &active_classes,
                            &active_props,
                            &active_dprops,
                            s,
                        )?)
                    })? {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    for c in cs {
                        if !add_expr_syms(
                            c,
                            &mut active_classes,
                            &mut active_props,
                            &mut active_dprops,
                        )? {
                            return Ok(None);
                        }
                    }
                }
                K::DisjointClasses(cs) => {
                    let mut non_empty = 0;
                    for c in cs.as_slice() {
                        if !expr_is_bot_empty(c, &active_classes, &active_props, &active_dprops, s)?
                        {
                            non_empty += 1;
                            if non_empty > 1 {
                                break;
                            }
                        }
                    }
                    if non_empty <= 1 {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    for c in cs.as_slice() {
                        if !add_expr_syms(
                            c,
                            &mut active_classes,
                            &mut active_props,
                            &mut active_dprops,
                        )? {
                            return Ok(None);
                        }
                    }
                }
                K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                    if !active_props.contains(p.named().as_str()) {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    if !add_expr_syms(
                        c,
                        &mut active_classes,
                        &mut active_props,
                        &mut active_dprops,
                    )? {
                        return Ok(None);
                    }
                }
                K::SubObjectPropertyOf(sub, sup) => {
                    let fire = match sub {
                        SubObjectPropertyExpression::Expression(p) => {
                            active_props.contains(p.named().as_str())
                        }
                        SubObjectPropertyExpression::Chain(ch) => {
                            !s.scan_any(ch, |p| Ok(!active_props.contains(p.named().as_str())))?
                        }
                    };
                    if !fire {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    s.hash_set_insert(&mut active_props, sup.named().as_str())?;
                }
                K::EquivalentObjectProperties(ps) => {
                    if !s.scan_any(ps, |p| Ok(active_props.contains(p.named().as_str())))? {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    for p in ps {
                        s.scan_step()?;
                        s.hash_set_insert(&mut active_props, p.named().as_str())?;
                    }
                }
                K::InverseObjectProperties(a, b) => {
                    let na = a.named().as_str();
                    let nb = b.named().as_str();
                    if !active_props.contains(na) && !active_props.contains(nb) {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    s.hash_set_insert(&mut active_props, na)?;
                    s.hash_set_insert(&mut active_props, nb)?;
                }
                K::DataPropertyDomain(dp, c) => {
                    if !active_dprops.contains(dp.as_str()) {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    if !add_expr_syms(
                        c,
                        &mut active_classes,
                        &mut active_props,
                        &mut active_dprops,
                    )? {
                        return Ok(None);
                    }
                }
                K::SubDataPropertyOf(a, b) => {
                    if !active_dprops.contains(a.as_str()) {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    s.hash_set_insert(&mut active_dprops, b.as_str())?;
                }
                K::EquivalentDataProperties(ds) => {
                    if !s.scan_any(ds, |d| Ok(active_dprops.contains(d.as_str())))? {
                        continue;
                    }
                    triggered[ti] = true;
                    changed = true;
                    for d in ds {
                        s.scan_step()?;
                        s.hash_set_insert(&mut active_dprops, d.as_str())?;
                    }
                }
                _ => {}
            }
        }
        if !changed {
            break;
        }
    }

    let mut out = Vec::new();
    s.reserve(&mut out, module.len() - drop_count)?;
    for (idx, &ax) in module.iter().enumerate() {
        s.scan_step()?;
        if !drop_mask[idx] {
            out.push(ax);
        }
    }
    Ok(Some(out))
}

/// Only definition projection can use this result. It already has the
/// certified core rows. The taxonomy here is exact on the additional
/// queries, and a lower bound elsewhere. It never becomes a public answer.
pub(super) fn probe_batch(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    probes: super::definition_projection::Probes,
    core: Option<&Taxonomy>,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let mut effort = Effort {
        probes: Some(probes),
        ..Effort::default()
    };
    let retained = sat.pre_plan_live_bytes_poll(session.held, session.limits)?;
    let Some((ok, tax, mut stats)) = classify_inner(
        sat,
        rows,
        session,
        retained,
        true,
        &mut effort,
        false,
        core,
        None,
    )?
    else {
        return Ok(None);
    };
    stats.bounds_runs = effort.runs;
    stats.bounds_settled = effort.settled;
    stats.bounds_guarded = effort.guarded;
    stats.bounds_split = effort.split;
    stats.bounds_tableau = effort.tableau;
    stats.bounds_certified = true;
    Ok(Some((ok, tax, stats)))
}

/// Classifies `rows` in full from Horn bounds, or declines. `held` is the answer of the
/// fallback, which stays live beside the call, and `fallback_consistent` is its verdict.
/// On an answer the saturation holds the state of the last lower bound's run, as it
/// would after a run on those axioms.
///
/// A fallback that found its axioms inconsistent already has the ontology's verdict, and
/// no upper bound of an inconsistent ontology has a model. The call then makes the first
/// lower bound's run only. An inconsistent run of that bound leaves no axiom out and is
/// the answer, and the call declines when the run is consistent.
pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    held: usize,
    fallback_consistent: bool,
    effort: &mut Effort,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    if let Some(ans) = complement::classify(sat, rows, session, held, 1, effort)? {
        return Ok(Some(ans));
    }
    let limits = session.limits;
    let initial_retained =
        sat.pre_plan_live_bytes_poll(session.held.saturating_add(held), limits)?;
    // A dense assertion graph can exceed the Horn budget even before
    // classification reaches the first bound. A quotient is useful only
    // for a cold run, where there is no previous realization to update.
    if fallback_consistent && sat.index.is_none() && rows.len() >= 65_536 {
        match aliases::classify(sat, rows, session, initial_retained, effort) {
            Ok(None) | Err(Error::Memory { .. }) => {}
            answer => return answer,
        }
    }
    // When the fallback ran with `horn_defer = true` (e.g. after `counting_over` -> Horn
    // deferral, where `classify/mod.rs` did not shed `sat`), `sat` can occupy more than a
    // quarter of `bounds_limit`, leaving too little headroom for even the initial lower
    // bound beside it. Shed `sat` locally when there is no tight deadline and restore its
    // exact deferred-Horn fallback state if bounds decline.
    let local_shed = fallback_consistent
        && session.defer.get()
        && sat.index.is_some()
        && limits.deadline.is_none()
        && limits.max_memory.is_some_and(|m| initial_retained > m / 4);
    let saved_meta = if local_shed {
        let meta = (
            sat.query_cache_parent.clone(),
            sat.distinct_axioms,
            sat.incremental_intent,
            sat.no_counting,
        );
        sat.kept = None;
        sat.reset_empty();
        sat.query_cache_parent = meta.0.clone();
        sat.distinct_axioms = meta.1;
        sat.incremental_intent = meta.2;
        sat.no_counting = meta.3;
        Some(meta)
    } else {
        None
    };
    let retained = if local_shed {
        sat.pre_plan_live_bytes_poll(session.held.saturating_add(held), limits)?
    } else {
        initial_retained
    };
    // A plain upper bound turns every negative universal into Thing. Many
    // definitions of that form put every element into many named classes and
    // can make even a rejected pick expensive. Try the assigned, guarded
    // certificate first. Its failure leaves the usual sequence available.
    let try_assigned = fallback_consistent && prefers_assigned(rows, limits)?;
    let mut result = classify_inner(
        sat,
        rows,
        session,
        retained,
        fallback_consistent,
        effort,
        try_assigned,
        None,
        None,
    );
    if try_assigned && matches!(result, Ok(None) | Err(Error::Memory { .. })) {
        result = classify_inner(
            sat,
            rows,
            session,
            retained,
            fallback_consistent,
            effort,
            false,
            None,
            None,
        );
    }
    if local_shed
        && matches!(
            result,
            Ok(None) | Err(Error::Memory { .. } | Error::Timeout)
        )
    {
        let mut restore_peak = session.peak.get();
        let restore_limits = Limits {
            deadline: None,
            ..limits.clone()
        };
        sat.kept = None;
        sat.reset_empty();
        sat.skip_dl = true;
        sat.horn_defer = true;
        let _ = sat.run(
            rows,
            None,
            session.held,
            &restore_limits,
            session.admitted,
            &mut restore_peak,
            false,
            AttemptProvenance::Ineligible,
        );
        sat.horn_defer = false;
        sat.skip_dl = false;
        if let Some((qcp, distinct, inc_intent, no_counting)) = saved_meta {
            sat.query_cache_parent = qcp;
            sat.distinct_axioms = distinct;
            sat.incremental_intent = inc_intent;
            sat.no_counting = no_counting;
        }
        session.peak.set(restore_peak);
    }
    result
}

/// A small mixed ledger that survived a second upper can be handed to
/// exact settlement. Unknown type rows and unproved consistency never
/// qualify. The caller keeps every open pair if settlement declines.
fn small_mixed_remainder(
    splits: usize,
    (unsat, _, classes, types): (usize, usize, usize, usize),
) -> bool {
    splits >= 2 && unsat == 0 && types != 0 && classes.saturating_add(types) <= 32
}

enum SplitRun {
    Ran {
        width: usize,
        folded: bool,
        shrunk: bool,
        this_unsat: usize,
    },
    Duplicate {
        width: usize,
        folded_unsat: Option<usize>,
    },
    Stop,
}

impl SplitRun {
    // A duplicate cannot shrink the ledger again. Its earlier collapse still
    // calls for isolation, including when encountered partway through a bisection.
    fn for_rotation(self, threshold: usize) -> Self {
        match self {
            Self::Duplicate {
                width,
                folded_unsat,
            } if folded_unsat.is_none_or(|n| n > threshold) => Self::Ran {
                width,
                folded: folded_unsat.is_some(),
                shrunk: false,
                this_unsat: folded_unsat.unwrap_or(usize::MAX),
            },
            other => other,
        }
    }
}

enum Avoidance {
    Fallback,
    Continue,
    Stop,
}

/// Shun compatible targets at both depths before rotating. Other ledgers keep
/// the ordinary single-target order after rotation. Only an accepted upper can
/// witness exhaustion, and the next mask always reads the new intersection.
fn avoid_targets(
    cap: &mut Cap,
    heads: Option<&[split::Head]>,
    tax: &Taxonomy,
    rows: &Closure,
    best_unsat: usize,
    s: &Scratch<'_>,
    mut run: impl FnMut(&mut Cap, &[u64]) -> Result<SplitRun, Error>,
) -> Result<Avoidance, Error> {
    let words = tax.nodes().len().div_ceil(64);
    let mut held = Held::new(s.meter);
    let mut bits = Vec::new();
    if !s.spend_and_poll(2 * words)? {
        return Ok(Avoidance::Fallback);
    }
    if let Err(e) = held.reserve_vec(&mut bits, 2 * words, s) {
        return match e {
            Error::Memory { .. } => Ok(Avoidance::Fallback),
            e => Err(e),
        };
    }
    bits.resize(2 * words, 0u64);
    let (tried, mask) = bits.split_at_mut(words);
    let mut result = Avoidance::Fallback;
    for _ in 0..AVOIDING {
        if !s.spend_and_poll(3 * words)? {
            break;
        }
        mask.fill(0);
        match split::select_targets(heads, tax, rows, cap, tried, mask, s) {
            Ok(true) => {}
            Ok(false) | Err(ScanStop::Caller(Error::Memory { .. })) => break,
            Err(ScanStop::Over) => return Ok(Avoidance::Stop),
            Err(ScanStop::Caller(e)) => return Err(e),
        }
        let pass = run(cap, mask)?;
        if matches!(pass, SplitRun::Stop) || cap.broken || (!cap.apart() && !cap.has_open()) {
            return Ok(Avoidance::Stop);
        }
        let shrunk = match pass {
            SplitRun::Ran {
                folded: true,
                shrunk,
                this_unsat,
                ..
            } if this_unsat <= collapse_threshold(best_unsat) => shrunk,
            // Even after an earlier clean pass, retry the surviving targets
            // individually if their joint choice failed or was already seen.
            _ if heads.is_some() => return Ok(Avoidance::Fallback),
            _ => false,
        };
        result = Avoidance::Continue;
        for (word, &add) in tried.iter_mut().zip(mask.iter()) {
            *word |= add;
        }
        // Singleton retries record attempts only. They never authorize
        // an earlier handoff to exact settlement.
        if heads.is_none() {
            continue;
        }
        if s.limits.dl_attempt_work.is_none() && cap.tiny_class_ledger() {
            let Some(exhausted) = ScanStop::finish(cap.targets_exhausted(tried, s))? else {
                return Ok(Avoidance::Stop);
            };
            if exhausted {
                cap.exhausted_targets = true;
                return Ok(Avoidance::Stop);
            }
        }
        if !shrunk {
            break;
        }
    }
    Ok(result)
}

fn collapse_threshold(best_unsat: usize) -> usize {
    best_unsat
        .saturating_mul(4)
        .max(best_unsat.saturating_add(256))
        .max(512)
}

/// Keep a medium lower bound only on an unrestricted run with room
/// for a second state. The first is already charged in `live` and stays
/// charged until it is returned or dropped before a refinement.
fn keep_lower(limits: &Limits, bytes: usize, live: usize) -> bool {
    let small = bytes <= 32 << 20;
    limits.charge.is_none()
        && (small
            || (bytes <= 256 << 20
                && limits.deadline.is_none()
                && limits.cancelled.is_none()
                && limits.dl_work.is_none()
                && limits.dl_attempt_work.is_none()
                && limits.dl_attempt_width.is_none()
                && limits.horn_memory.is_none()))
        && limits
            .max_memory
            .is_none_or(|m| m >= 256 << 20 && live.saturating_add(bytes) <= m / 4)
}

/// Find common disjunct supers and count consequences in the part of the
/// terminology reachable from the rewritten classes. Any subset suffices
/// for a lower bound. An absent name or individual supplies no evidence.
/// Only the later full run can supply the taxonomy and individual types.
fn seed_lower(
    base: &[&K],
    triggers: &[&K],
    rows: &[&K],
    s: &Scratch<'_>,
    classify: impl FnOnce(&[&K]) -> Result<Option<Taxonomy>, Error>,
) -> Result<Option<Vec<K>>, Error> {
    let mut held = Held::new(s.meter);
    let mut seeds = Vec::new();
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    for ax in triggers {
        visit_axiom_entities(ax, &mut |e| {
            scan.step()?;
            if let EntityRef::Class(c) = e {
                held.push_vec(&mut seeds, c.as_str(), s)?;
            }
            Ok::<(), Error>(())
        })?;
    }
    if seeds.is_empty() {
        return Ok(None);
    }
    let mut given = Vec::new();
    held.reserve_vec(&mut given, base.len(), s)?;
    for &ax in base {
        scan.step()?;
        // A disjoint class can rule out a branch even when the
        // disjointness is bottom-local for the union alone. Include
        // both sides and their superclasses in the terminology pass.
        if let K::DisjointClasses(cs) = ax {
            for c in cs.as_slice() {
                scan.step()?;
                if let C::Class(c) = c {
                    held.push_vec(&mut seeds, c.as_str(), s)?;
                }
            }
        }
        if !assertion(ax) {
            given.push(ax);
        }
    }
    let stopped = OnceCell::new();
    let stop = || record_stop(s.limits, &stopped);
    let module = match crate::transform::bottom_module_iris_refs(&given, &seeds, &stop, s.meter) {
        Ok(Some(v)) => HeldVec::new(s.meter, v),
        Ok(None) | Err(Stopped::Memory) => return Ok(None),
        Err(Stopped::Caller) => return Err(stopped.into_inner().unwrap_or(Error::Cancelled)),
    };
    drop((given, seeds, held));
    if module.len() >= base.len() / 4 {
        return Ok(None);
    }
    let Some(tax) = classify(&module)? else {
        return Ok(None);
    };
    s.grow(tax.estimated_bytes())?;
    let Some(closed) = closure(&tax, false, s)? else {
        return Ok(None);
    };
    let common = Common {
        tax: &tax,
        rows: &closed,
        names: &[],
        types: &[],
        s,
        stopped: RefCell::new(None),
    };
    let Some((refined, _)) = variant(triggers, false, 0, Some(&common), None, s)? else {
        return Ok(None);
    };
    let Some(mut refined) = split::counts(rows, refined, &tax, &closed, s)? else {
        return Ok(None);
    };
    if let Some(read) = guarded::clauses(triggers, guarded::Deep::Nested, s)? {
        for k in &read.horn {
            scan.step()?;
            s.grow(dl_reduce::axiom_retained_heap_bytes(k))?;
            s.push(&mut refined, k.clone())?;
        }
        if let Some(lemmas) = guarded::lemmas(&read, &module, triggers, &common, refined.len(), s)?
        {
            lemmas.transfer_into(&mut refined, s)?;
        }
    }
    Ok(Some(refined))
}

/// Additional lower lemmas are optional. For a large counted bound
/// start checking the upper certificate after one refinement. A union
/// moved out of an existential can still expose new common fillers on
/// the next round, so keep iterating in that case.
fn single_counted_refinement(counted: bool, moved_unions: bool, lower_bytes: usize) -> bool {
    counted && !moved_unions && lower_bytes >= 256 << 20
}

fn small_guard_remainder(
    medium: bool,
    (unsat, _, pairs, types): (usize, usize, usize, usize),
) -> bool {
    let (roots, limit) = if medium { (512, 2048) } else { (256, 512) };
    unsat <= roots && pairs.saturating_add(types) <= limit
}

fn prefer_universal_profiles(choices: usize, triggers: usize) -> bool {
    choices >= 1024 && choices >= triggers.div_ceil(2)
}

fn prefers_assigned(rows: &[&K], limits: &Limits) -> Result<bool, Error> {
    const MANY_UNIVERSALS: usize = 64;
    let mut count = 0;
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(32) {
            poll(limits)?;
        }
        if let K::EquivalentClasses(cs) = ax
            && cs.len() == 2
            && matches!(cs.first(), Some(C::Class(_)))
            && matches!(cs.last(), Some(C::ObjectAllValuesFrom(..)))
        {
            count += 1;
            if count == MANY_UNIVERSALS {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether every plain upper bound is inconsistent because of an enumeration. A
/// definition `X ≡ {a1, ..., an}` puts every member in `X`, and a plain upper bound
/// strengthens `X ⊑ {a1, ..., an}` to `X ⊑ {ai}` for one member, which makes every
/// member equal to `ai`. When some axiom states two of the members different, no pick is
/// consistent. Such an ontology takes the bounds that pick by profile, and a plain
/// bound's run would prove nothing.
fn enumeration_refutes_plain(
    rows: &[&K],
    triggers: &[&K],
    s: &Scratch<'_>,
) -> Result<bool, ScanStop> {
    poll(s.limits)?;
    let mut held = Held::new(s.meter);
    // each member of such an enumeration with the place of its enumeration
    let mut member: FxHashMap<&NamedIndividual, Option<usize>> = FxHashMap::default();
    // One stamp per enumeration. A row index cannot equal the unused stamp.
    let mut seen = Vec::new();
    for &ax in triggers {
        s.scan_step()?;
        let K::EquivalentClasses(cs) = ax else {
            continue;
        };
        for c in cs.iter() {
            s.scan_step()?;
            let C::ObjectOneOf(members) = c else {
                continue;
            };
            if members.len() < 2 {
                continue;
            }
            for i in members.iter() {
                s.scan_step()?;
                if let Individual::Named(name) = i {
                    // a member of two enumerations counts for the first
                    let slot = held.map_entry(&mut member, name, s)?;
                    if slot.is_none() {
                        *slot = Some(seen.len());
                    }
                }
            }
            held.push_vec(&mut seen, usize::MAX, s)?;
        }
    }
    if member.is_empty() {
        return Ok(false);
    }
    for (row, &ax) in rows.iter().enumerate() {
        s.scan_step()?;
        let K::DifferentIndividuals(names) = ax else {
            continue;
        };
        for i in names.iter() {
            s.scan_step()?;
            if let Individual::Named(name) = i
                && let Some(&Some(e)) = member.get(name)
            {
                if seen[e] == row {
                    return Ok(true);
                }
                seen[e] = row;
            }
        }
    }
    Ok(false)
}

/// A filler of an exact cardinality occurs in both polarities. Carry both
/// bits on one stack entry so nested cardinalities still take linear work.
fn has_many_neg_universals(
    triggers: &[&K],
    threshold: usize,
    s: &Scratch<'_>,
) -> Result<bool, ScanStop> {
    const POS: u8 = 1;
    const NEG: u8 = 2;
    let mut held = Held::new(s.meter);
    let mut stack = Vec::new();
    let mut count = 0;
    for &ax in triggers {
        s.scan_step()?;
        stack.clear();
        match ax {
            K::SubClassOf(sub, sup) => {
                held.push_vec(&mut stack, (sub, NEG), s)?;
                held.push_vec(&mut stack, (sup, POS), s)?;
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    s.scan_step()?;
                    held.push_vec(&mut stack, (c, POS | NEG), s)?;
                }
            }
            K::DisjointUnion(_, cs) | K::DisjointClasses(cs) => {
                let mask = if matches!(ax, K::DisjointClasses(_)) {
                    NEG
                } else {
                    POS | NEG
                };
                for c in cs {
                    s.scan_step()?;
                    held.push_vec(&mut stack, (c, mask), s)?;
                }
            }
            K::ClassAssertion(c, _)
            | K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c) => held.push_vec(&mut stack, (c, POS), s)?,
            _ => continue,
        }
        while let Some((ce, mask)) = stack.pop() {
            s.scan_step()?;
            match ce {
                C::ObjectAllValuesFrom(..) if mask & NEG != 0 => {
                    count += 1;
                    if count >= threshold {
                        return Ok(true);
                    }
                    break;
                }
                C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                    for child in cs {
                        s.scan_step()?;
                        held.push_vec(&mut stack, (child, mask), s)?;
                    }
                }
                C::ObjectAllValuesFrom(_, f)
                | C::ObjectSomeValuesFrom(_, f)
                | C::ObjectMinCardinality(_, _, Some(f)) => {
                    held.push_vec(&mut stack, (f.as_ref(), mask), s)?
                }
                C::ObjectComplementOf(f) | C::ObjectMaxCardinality(_, _, Some(f)) => held
                    .push_vec(
                        &mut stack,
                        (f.as_ref(), ((mask & POS) << 1) | (mask >> 1)),
                        s,
                    )?,
                C::ObjectExactCardinality(_, _, Some(f)) => {
                    held.push_vec(&mut stack, (f.as_ref(), POS | NEG), s)?
                }
                _ => {}
            }
        }
    }
    Ok(false)
}

/// Carry the charge through every exit from an attempt, including a refusal
/// inside a nested scan. Its allocations drop before the next attempt.
struct SaveRowWork<'a> {
    spent: &'a Cell<usize>,
    total: &'a mut usize,
}

impl Drop for SaveRowWork<'_> {
    fn drop(&mut self) {
        *self.total = self.spent.get();
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_inner(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    retained: usize,
    fallback_consistent: bool,
    effort: &mut Effort,
    assigned_only: bool,
    core: Option<&Taxonomy>,
    trial: Option<&private_abox::Trial>,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    let start = Instant::now();
    let accept = |n| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits,
        work: Cell::new(effort.row_work),
    };
    let _save = SaveRowWork {
        spent: &s.work,
        total: &mut effort.row_work,
    };
    // Component runs add session.held themselves. Retention decisions need
    // the full live total, including the enclosing classification.
    let live_bytes = |meter: &Meter<'_>| retained.saturating_add(meter.mark());
    let beside = |meter: &Meter<'_>| live_bytes(meter).saturating_sub(session.held);

    #[cfg(test)]
    if assigned_only && tests::EXHAUST_ASSIGNED.replace(false) {
        s.work.set(ROW_WORK);
    }

    let private = if let Some(trial) = trial {
        let Some(plan) = ScanStop::finish(private_abox::Plan::build(rows, trial, &s))? else {
            return Ok(None);
        };
        Some(plan)
    } else {
        None
    };

    // Soundly eliminate fresh, singly-defined, unused datatypes before splitting into
    // Horn base and non-Horn triggers: every model of the remaining ontology extends to
    // the full ontology by interpreting each eliminated datatype as its defining range.
    let mut eliminated_datatypes = unused_datatype_definitions(rows, &s)?;
    let eliminated_data_oneof = eliminable_data_oneof_ranges(rows, &s)?;
    if !eliminated_data_oneof.is_empty() {
        let extra_bytes = crate::classify::hash_table_size(
            eliminated_datatypes.len() + eliminated_data_oneof.len(),
            size_of::<usize>(),
        );
        s.grow(extra_bytes)?;
        eliminated_datatypes.extend(eliminated_data_oneof);
    }

    // the axioms that every bound keeps, those it rewrites, and the names of the latter
    let mut base: Vec<&K> = Vec::new();
    let mut made = MeteredAxioms::new(&meter);
    let mut triggers: Vec<&K> = Vec::new();
    let mut classes: Vec<&Class> = Vec::new();
    let mut individuals: Vec<&NamedIndividual> = Vec::new();
    let mut mentioned: Vec<&NamedIndividual> = Vec::new();
    // whether a disjoint union of two models of the ontology's terminology is one: no
    // axiom holds the top object property where the union can break it. The bottom
    // object property is empty in every interpretation and in their union.
    let mut plain_roles = true;
    let mut individual_free_terminology = true;
    let mut only_enumerations = true;
    let mut enumerations = Vec::new();
    let mut enum_held = Held::new(&meter);
    // a guarded bound makes up classes and gives each named individual a profile
    let mut guardable = true;
    let mut role_choices = 0usize;
    let mut universal_choices = 0usize;
    let mut object_assertions = 0usize;
    let mut nameless: Vec<&Individual> = Vec::new();
    let mut scan = TerminologyScan { limits, steps: 0 };
    for (i, &ax) in rows.iter().enumerate() {
        scan.step()?;
        if !logical(ax)
            || eliminated_datatypes.contains(&i)
            || private.as_ref().is_some_and(|p| p.removes(i))
        {
            continue;
        }
        object_assertions += usize::from(matches!(ax, K::ObjectPropertyAssertion(..)));
        let horn = matches!(ax, K::Declaration(_)) || dl::is_horn_polled(ax, &mut || poll(limits))?;
        // The Horn shape test counts positive literals. A universal under
        // a complement can still be outside the Horn normalizer. Rewrite
        // this axiom with the other choices and check it in the tableau.
        let horn = horn
            && !(matches!(ax, K::SubClassOf(_, C::ObjectComplementOf(_)))
                && ScanStop::finish(has_many_neg_universals(&[ax], 1, &s))?.unwrap_or(false));
        let mut ours = true;
        let named_before = individuals.len();
        let mut unnamed = 0usize;
        let mut tops = false;
        visit_axiom_entities(ax, &mut |e| {
            scan.step()?;
            #[cfg(test)]
            tests::TERMINOLOGY_VISITS.set(tests::TERMINOLOGY_VISITS.get() + 1);
            match e {
                EntityRef::Class(c) => {
                    if c.as_str().starts_with(dl_reduce::PREFIX) {
                        ours = false;
                    }
                    if guarded::ours(c.as_str()) {
                        guardable = false;
                    }
                    if !horn {
                        s.push(&mut classes, c)?;
                    }
                }
                EntityRef::NamedIndividual(n) => {
                    if n.as_str().starts_with(dl_reduce::PREFIX) {
                        ours = false;
                    }
                    s.push(&mut individuals, n)?;
                    if !horn {
                        s.push(&mut mentioned, n)?;
                    }
                }
                EntityRef::ObjectProperty(p)
                    if p.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY =>
                {
                    tops = true
                }
                EntityRef::AnonymousIndividual => unnamed += 1,
                _ => {}
            }
            Ok::<(), Error>(())
        })?;
        if !ours {
            return Ok(None);
        }
        if tops && !union_keeps(ax, &mut scan)? {
            plain_roles = false;
        }
        if (unnamed != 0 || individuals.len() != named_before) && !assertion(ax) {
            individual_free_terminology = false;
            if let Some((C::Class(c), _)) = enumerated(ax) {
                enum_held.push_vec(&mut enumerations, c, &s)?;
            } else if !members_typed(ax) {
                only_enumerations = false;
            }
        }
        if unnamed > 0 {
            // an individual without a name outside an assertion has no profile
            let before = nameless.len();
            guarded::nameless(ax, &mut scan, &mut |i| s.push(&mut nameless, i))?;
            if nameless.len() - before != unnamed {
                guardable = false;
            }
        }
        if horn {
            s.push(&mut base, ax)?;
        } else {
            if matches!(
                ax,
                K::ObjectPropertyDomain(_, C::ObjectUnionOf(_))
                    | K::ObjectPropertyRange(_, C::ObjectUnionOf(_))
            ) {
                role_choices += 1;
            }
            if let K::SubClassOf(C::Class(_), C::ObjectAllValuesFrom(_, filler)) = ax
                && matches!(filler.as_ref(), C::ObjectUnionOf(_))
            {
                universal_choices += 1;
            }
            s.push(&mut triggers, ax)?;
        }
    }
    if let Some(plan) = &private {
        for k in &plan.declarations {
            if !s.spend(1)? {
                return Ok(None);
            }
            s.push(&mut base, k)?;
        }
    }
    if private.is_none() && triggers.is_empty() && eliminated_datatypes.is_empty() {
        return Ok(None);
    }
    let mut names: Vec<K> = Vec::new();
    if private.is_none()
        && !triggers.is_empty()
        && triggers.len() <= 64
        && rows.len() > FULL_TABLEAU_CAP
        && inactive::exact(&base, &triggers, &s)?
    {
        inactive::project(&triggers, &mut names, &s)?;
        triggers.clear();
    }
    let fixed = base.len();
    if !closed_unions(rows, &mut triggers, &mut base, &mut made, &s)? {
        return Ok(None);
    }
    let refined_unions = base.len() != fixed;
    for v in [&mut individuals, &mut mentioned] {
        super::certified::drop_near_repeats(v, limits)?;
        sort(v, limits)?;
        v.dedup();
    }
    sort(&mut nameless, limits)?;
    nameless.dedup();
    sort(&mut classes, limits)?;
    classes.dedup();
    // every bound keeps the names of the axioms it rewrites, so that the taxonomies and
    // the realizations of the bounds range over the same classes and individuals
    for &c in &classes {
        s.grow(c.as_str().len())?;
        s.push(&mut names, K::Declaration(Entity::Class(c.clone())))?;
    }
    for &n in &mentioned {
        s.grow(n.as_str().len())?;
        s.push(
            &mut names,
            K::ClassAssertion(thing(), Individual::Named(n.clone())),
        )?;
    }
    drop((classes, mentioned));
    // Horn normalization lowers `ObjectPropertyAssertion(p, a, b)` only in the forward
    // direction (`{a} ⊑ ∃p.{b}`). When the ontology has inverse, symmetric, inverse-
    // functional, or disjunctive-range object properties, also emit the equivalent
    // `ObjectPropertyAssertion(p⁻, b, a)` so Horn lower/upper bounds and final realization
    // fire inverse-role domains and sub-properties on `b`.
    let needs_inv_assertions = rows.iter().any(|ax| {
        matches!(
            ax,
            K::InverseObjectProperties(..)
                | K::SymmetricObjectProperty(_)
                | K::InverseFunctionalObjectProperty(_)
        )
    }) || triggers
        .iter()
        .any(|ax| matches!(ax, K::ObjectPropertyRange(..)));
    if needs_inv_assertions {
        for &ax in &base {
            if let K::ObjectPropertyAssertion(p, a, b) = ax
                && !matches!(
                    p.named().as_str(),
                    crate::vocab::OWL_TOP_OBJECT_PROPERTY
                        | crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY
                )
            {
                let inv_ax = K::ObjectPropertyAssertion(p.inverse(), b.clone(), a.clone());
                s.grow(dl_reduce::axiom_retained_heap_bytes(&inv_ax))?;
                s.push(&mut names, inv_ax)?;
            }
        }
    }
    for k in &names {
        s.push(&mut base, k)?;
    }

    // Keep the prepared prefix local to this call. Data-dependent
    // choices and all pass-specific rules still normalize independently.
    let mut seed_mem = Held::new(&meter);
    let seed = if !triggers.is_empty()
        && base.len() >= 100_000
        && limits.cancelled.is_none()
        && limits.deadline.is_none()
        && limits.charge.is_none()
        && limits
            .horn_memory
            .is_none_or(|n| n >= super::HORN_MEMORY_CEILING)
    {
        let allowance = (limits.max_memory.unwrap_or(usize::MAX) / 8).min(384 << 20);
        if allowance >= (32 << 20) && seed_mem.grow(allowance, &s).is_ok() {
            let made = match index::horn_base::Base::prepare(&mut base, allowance, limits) {
                Ok(seed) => seed,
                Err(Error::Memory { .. }) => None,
                Err(e) => return Err(e),
            };
            seed_mem.release(allowance - made.as_ref().map_or(0, |seed| seed.bytes()));
            made
        } else {
            None
        }
    } else {
        None
    };
    let seed_for = |first: &[&K], horn: bool| {
        seed.as_ref()
            .filter(|seed| {
                horn && first.len() >= seed.len
                    && first[..seed.len]
                        .iter()
                        .zip(&base)
                        .all(|(&a, &b)| std::ptr::eq(a, b))
            })
            .cloned()
    };

    // whether a run of Tier D counts, which only the run on a fallback's axioms does not
    let counting = Cell::new(true);
    let released_lower = Cell::new(0);
    let initial_lower = Cell::new(false);
    let run_on_outcome = |first: &[&K],
                          owned: &[K],
                          extra: &[K],
                          horn: bool,
                          runs: &mut usize|
     -> Result<RunOutcome<'_>, Error> {
        let len = first.len() + owned.len() + extra.len();
        let bytes = len * size_of::<&K>();
        s.grow(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
        let mut refs: Vec<&K> = Vec::with_capacity(len);
        refs.extend(first.iter().copied());
        refs.extend(owned.iter());
        refs.extend(extra.iter());
        let with = beside(&meter);
        let answer = with_released_lower(session, released_lower.get(), horn, |session| {
            let mut solve = |lower, session: &Session<'_>| {
                component_outcome(
                    lower,
                    session,
                    &refs,
                    with,
                    horn,
                    counting.get(),
                    seed_for(first, horn),
                    runs,
                )
            };
            if initial_lower.replace(false) {
                let answer = horn_delta::bounded(session, |inner| solve(true, inner))?;
                if !matches!(answer, ComponentOutcome::Memory) || limits.horn_memory.is_none() {
                    return Ok(answer);
                }
                // The private graph and its proof rows have gone away.
                // Retry the original cold policy, including deferral.
            }
            solve(false, session)
        });
        drop(refs);
        meter.free(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>());
        let (sat, ok, tax, stats) = match answer? {
            ComponentOutcome::Done(sat, ok, tax, stats) => (sat, ok, tax, stats),
            ComponentOutcome::Declined(excluded) => return Ok(RunOutcome::Declined(excluded)),
            ComponentOutcome::Memory => return Ok(RunOutcome::Memory),
        };
        // The run counts what it keeps above the bytes it was given, the session's and
        // `with`, and its taxonomy within that. The rest is the saturation's state.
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
        Ok(RunOutcome::Done((Live { sat, held }, ok, tax, stats, with)))
    };
    let run_on_sat_outcome = |first: &[&K],
                              other: &[&K],
                              owned: &[K],
                              extra: &[K],
                              sources: usize,
                              runs: &mut usize|
     -> Result<RunSatOutcome<'_>, Error> {
        let len = first.len() + other.len() + owned.len() + extra.len();
        let bytes = len * size_of::<&K>();
        s.grow(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
        let mut refs: Vec<&K> = Vec::with_capacity(len);
        let mut scan = TerminologyScan { limits, steps: 0 };
        for ax in first.iter().chain(other).copied().chain(owned).chain(extra) {
            scan.step()?;
            refs.push(ax);
        }
        // Both locality paths append source and top declarations after
        // the enumeration axioms. Sort only those references.
        if sources != 0 {
            sort(&mut refs[len - sources..], limits)?;
        }
        let with = beside(&meter);
        let run = |sources, runs: &mut usize| {
            with_released_lower(session, released_lower.get(), true, |session| {
                component_sat_outcome(
                    session,
                    &refs,
                    with,
                    sources,
                    counting.get(),
                    seed_for(first, true),
                    runs,
                )
            })
        };
        let mut answer = run(sources, runs);
        if sources != 0
            && let Ok(ComponentSatOutcome::Done(sat, true, _)) = &mut answer
            && !split_top_ready(sat, limits)?
        {
            saturate::retire_contexts(sat, limits);
            drop(answer);
            answer = run(0, runs);
        }
        drop(refs);
        meter.free(bytes + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>());
        let (mut sat, ok, stats) = match answer? {
            ComponentSatOutcome::Done(sat, ok, stats) => (sat, ok, stats),
            ComponentSatOutcome::Declined => return Ok(RunSatOutcome::Declined),
            ComponentSatOutcome::Memory => return Ok(RunSatOutcome::Memory),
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
        // Both split and guarded attempts discard an inconsistent upper.
        if !ok {
            saturate::retire_contexts(&mut sat, limits);
        }
        Ok(RunSatOutcome::Done(Live { sat, held }, ok))
    };
    let run_on = |first: &[&K],
                  owned: &[K],
                  extra: &[K],
                  horn: bool,
                  runs: &mut usize|
     -> Result<Option<Ran<'_>>, Error> {
        match run_on_outcome(first, owned, extra, horn, runs)? {
            RunOutcome::Done(ran) => Ok(Some(ran)),
            RunOutcome::Declined(_) | RunOutcome::Memory => Ok(None),
        }
    };
    let run = |owned: &[K], extra: &[K], horn: bool, runs: &mut usize| {
        run_on(&base, owned, extra, horn, runs)
    };
    let finish = |sat: &mut Saturation,
                  live: Live<'_>,
                  consistent: bool,
                  tax: Taxonomy,
                  mut stats: Stats,
                  with: usize|
     -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
        // Only original-signature settlement can publish a private plan.
        if private.is_some() {
            return Ok(None);
        }
        // the meter holds the answer's saturation, and its taxonomy is live beside it
        let live_bytes = beside(&meter).saturating_add(tax.estimated_bytes());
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
        answer.query_cache_parent = sat.query_cache_parent.clone();
        answer.distinct_axioms = sat.distinct_axioms;
        answer.incremental_intent = sat.incremental_intent;
        answer.horn_lower = false;
        // the switch of the run that made the answer is not the caller's
        answer.no_counting = sat.no_counting;
        answer.projected = true;
        *sat = answer;
        drop(held);
        Ok(Some((consistent, tax, stats)))
    };

    // After datatype elimination or a checked projection, one Horn
    // run may already answer all named hierarchy and type queries.
    if private.is_none() && triggers.is_empty() {
        let Some((answer, consistent, tax, stats, with)) = run(&[], &[], true, &mut effort.runs)?
        else {
            return Ok(None);
        };
        return finish(sat, answer, consistent, tax, stats, with);
    }

    // Probe axioms conservatively extend the core. A source block may
    // contain only a bottom-locality module, but every full-core model
    // satisfies that module and the common supers used here. The module
    // preserves the requested source rows. Unknown proxies add nothing.
    let initial = if let Some(tax) = core {
        let Some(closed) = closure(tax, false, &s)? else {
            return Ok(None);
        };
        let common = Common {
            tax,
            rows: &closed,
            names: &[],
            types: &[],
            s: &s,
            stopped: RefCell::new(None),
        };
        let result = variant(&triggers, false, 0, Some(&common), None, &s)?;
        meter.free(closure_bytes(&closed));
        result
    } else {
        variant(&triggers, false, 0, None, None, &s)?
    };
    let Some((mut lower, _)) = initial else {
        return Ok(None);
    };
    let allow_tableau = !assigned_only
        && limits.dl_work.is_none()
        && limits.dl_attempt_work.is_none()
        && limits.dl_attempt_width.is_none();
    let counted_pair = !assigned_only && guardable && split::has_counted_pair(&triggers);
    // Avoid saturating a large assertion graph twice for a single
    // refinement. Every lower lemma is optional. A failed prepass
    // releases its scratch and leaves the normal schedule intact.
    if rows.len() >= 100_000
        && individuals.len() >= 10_000
        && object_assertions == 0
        && counted_pair
        && triggers.len() <= 64
        && !refined_unions
        && core.is_none()
        && allow_tableau
        && limits.deadline.is_none()
        && limits.cancelled.is_none()
        && limits.charge.is_none()
        && limits
            .horn_memory
            .is_none_or(|m| m >= super::HORN_MEMORY_CEILING)
        && limits
            .max_memory
            .is_none_or(|m| m >= super::HORN_MEMORY_CEILING)
    {
        let mark = meter.mark();
        let prepass = seed_lower(&base, &triggers, rows, &s, |module| {
            Ok(match run_on(module, &lower, &[], true, &mut effort.runs)? {
                Some((_, true, tax, _, _)) => Some(tax),
                _ => None,
            })
        });
        match prepass {
            Ok(Some(more)) => {
                let old = vec_bytes(&lower).saturating_add(heap(&lower));
                for k in more {
                    scan.step()?;
                    s.push(&mut lower, k)?;
                }
                sort(&mut lower, limits)?;
                let mut kept = vec_bytes(&lower);
                let mut end = 0;
                for i in 0..lower.len() {
                    scan.step()?;
                    if end == 0 || lower[end - 1] != lower[i] {
                        kept = kept.saturating_add(dl_reduce::axiom_retained_heap_bytes(&lower[i]));
                        lower.swap(i, end);
                        end += 1;
                    }
                }
                lower.truncate(end);
                meter.settle(mark, old, kept);
            }
            Ok(None) | Err(Error::Memory { .. }) => meter.settle(mark, 0, 0),
            Err(e) => return Err(e),
        }
    }
    // A Horn exclusion can weaken a lower bound, never an upper bound.
    // Reclassify the accepted subset exactly and require a full tableau
    // verdict on the original rows before publishing its consequences.
    let mut subset = None;
    initial_lower.set(
        rows.len() >= 10_000
            && individuals.len() < 64
            && allow_tableau
            && !session.defer.get()
            && horn_delta::candidate(limits, live_bytes(&meter)),
    );
    let (low, consistent, mut low_tax, low_stats, low_with) =
        match run_on_outcome(&base, &lower, &[], true, &mut effort.runs)? {
            RunOutcome::Done(answer) => answer,
            RunOutcome::Declined(excluded)
                if private.is_none()
                    && !excluded.is_empty()
                    && allow_tableau
                    && fallback_consistent
                    && rows.len() <= FULL_TABLEAU_CAP =>
            {
                let mut held = Held::new(&meter);
                held.grow(super::excluded_copy_bytes(&excluded), &s)?;
                let mut omitted = Vec::new();
                let mut accepted = Vec::new();
                for e in &excluded {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if !matches!(
                        &e.axiom,
                        K::SubClassOf(..)
                            | K::EquivalentClasses(..)
                            | K::ClassAssertion(..)
                            | K::DisjointClasses(..)
                            | K::ObjectPropertyRange(..)
                            | K::ObjectPropertyDomain(..)
                    ) {
                        return Ok(None);
                    }
                    held.push_vec(&mut omitted, &e.axiom, &s)?;
                    visit_axiom_entities(&e.axiom, &mut |entity| {
                        let declaration = match entity {
                            EntityRef::Class(c) => K::Declaration(Entity::Class(c.clone())),
                            EntityRef::NamedIndividual(n) => {
                                K::ClassAssertion(thing(), Individual::Named(n.clone()))
                            }
                            _ => return Ok(()),
                        };
                        s.grow(dl_reduce::axiom_retained_heap_bytes(&declaration))?;
                        s.push(&mut lower, declaration)
                    })?;
                }
                sort(&mut omitted, limits)?;
                for &ax in &base {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    if omitted.binary_search(&ax).is_err() {
                        s.push(&mut accepted, ax)?;
                    }
                }
                lower.retain(|ax| omitted.binary_search(&ax).is_err());
                drop(omitted);
                drop((excluded, held));
                let Some(answer) = run_on(&accepted, &lower, &[], true, &mut effort.runs)? else {
                    return Ok(None);
                };
                subset = Some(accepted);
                answer
            }
            _ => return Ok(None),
        };
    if !consistent {
        // the lower bound has no model, so the ontology has none
        return finish(sat, low, false, low_tax, low_stats, low_with);
    }
    if !fallback_consistent {
        // The ontology has no model, so no upper bound has one, and this lower bound
        // does not show it. The fallback derived its verdict from the axioms it took,
        // which every model of the ontology satisfies. A run of Tier D on those axioms
        // alone, with the names of the ones it left out, leaves no axiom out, and an
        // inconsistent run of it is the answer.
        meter.free(heap(&lower) + vec_bytes(&lower));
        low.retire(limits);
        drop((low_tax, low_stats, lower));
        let mut left: Vec<&K> = Vec::new();
        for e in &sat.excluded {
            if !s.spend(1)? {
                return Ok(None);
            }
            s.push(&mut left, &e.axiom)?;
        }
        sort(&mut left, limits)?;
        left.dedup();
        let mut taken: Vec<&K> = Vec::new();
        for (i, &ax) in rows.iter().enumerate() {
            if i.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            if logical(ax) && left.binary_search(&ax).is_err() {
                s.push(&mut taken, ax)?;
            }
        }
        if left.is_empty() || taken.is_empty() {
            return Ok(None);
        }
        // the classes and individuals of the axioms left out stay in the answer
        let mut named: Vec<K> = Vec::new();
        for &ax in &left {
            if !s.spend(1)? {
                return Ok(None);
            }
            visit_axiom_entities(ax, &mut |e| {
                let k = match e {
                    EntityRef::Class(c) => K::Declaration(Entity::Class(c.clone())),
                    EntityRef::NamedIndividual(n) => {
                        K::ClassAssertion(thing(), Individual::Named(n.clone()))
                    }
                    _ => return Ok(()),
                };
                s.grow(dl_reduce::axiom_retained_heap_bytes(&k))?;
                s.push(&mut named, k)
            })?;
        }
        sort(&mut named, limits)?;
        named.dedup();
        drop(left);
        // the fallback of a run that passed its counting bound ran without counting
        counting.set(false);
        let Some((run, false, tax, stats, with)) =
            run_on(&taken, &named, &[], false, &mut effort.runs)?
        else {
            return Ok(None);
        };
        return finish(sat, run, false, tax, stats, with);
    }
    // The types are read while the saturation lives, and the rows are closed after it
    // drops, so that the two are not held at once. When generous memory headroom is
    // available and the lower-bound saturation is compact, retain it so that if no
    // further axioms are proved by bounds/tableau we can return it directly without a
    // redundant final Horn run.
    let can_keep_low =
        |bytes: usize, meter: &Meter<'_>| keep_lower(limits, bytes, live_bytes(meter));
    s.grow(low_tax.estimated_bytes())?;
    let Some(mut low_types) = types(&low.sat, &low_tax, &individuals, false, &s)? else {
        return Ok(None);
    };
    // Ground class and type generators cannot change the told role
    // hierarchy. Capture it while the corresponding lower index is live.
    let direct = matches!(
        effort.probes,
        None | Some(super::definition_projection::Probes::Joint)
    ) && subset.is_none()
        && nameless.is_empty()
        && individuals.len() < u32::MAX as usize
        && limits.charge.is_none()
        && limits.deadline.is_none()
        && limits.cancelled.is_none()
        && limits.dl_work.is_none()
        && limits.dl_attempt_work.is_none()
        && limits.dl_attempt_width.is_none()
        && limits.max_memory.is_none_or(|m| m >= 256 << 20);
    let capture = |low: &Live<'_>| {
        if (direct || private.is_some()) && low.sat.index.is_some() && !low.sat.dirty {
            let extra = private.as_ref().map_or(&[][..], |p| p.roles.as_slice());
            publish::capture(&low.sat, extra, &s)
        } else {
            Ok(None)
        }
    };
    let mut roles = capture(&low)?;
    let lower_bytes = Cell::new(low.held.bytes);
    let warm = low.sat.horn_lower && horn_delta::eligible(&low, &s, live_bytes(&meter));

    let retry = LowerRetry {
        released: &released_lower,
        scratch: &s,
    };
    let mut saved_low = if warm || can_keep_low(low.held.bytes, &meter) {
        Some((low, low_stats, low_with))
    } else {
        let released = low.held.bytes;
        low.retire(limits);
        released_lower.set(released);
        None
    };
    let Some(mut low_rows) = retry.prepare(&mut saved_low, || closure(&low_tax, false, &s))? else {
        return Ok(None);
    };

    let first_closure_bytes = closure_bytes(&low_rows);
    if private.is_none() && subset.is_none()
        && !refined_unions
        // Both Horn directions must have survived variant's filtering.
        && lower.len() == triggers.len().saturating_mul(2)
        && individuals.is_empty()
        && nameless.is_empty()
        && let Some(extra) = retry.prepare(&mut saved_low, || covered::prove(&triggers, &base, &low_tax, &low_rows, &s))?
    {
        retire_lower(saved_low, limits);
        let bytes = low_tax
            .estimated_bytes()
            .saturating_add(first_closure_bytes)
            .saturating_add(vec_bytes(&low_types));
        drop((low_tax, low_rows, low_types));
        meter.free(bytes);
        let Some((answer, true, tax, stats, with)) =
            run(&lower, extra.as_slice(), true, &mut effort.runs)?
        else {
            return Ok(None);
        };
        return finish(sat, answer, true, tax, stats, with);
    }

    const SMALL_OPEN: usize = 64;
    const EARLY_TABLEAU_MIN_AXIOMS: usize = 128;
    const EARLY_TABLEAU_WORK: usize = 24_000_000;
    const EARLY_TABLEAU_IND_PAIR_CAP: usize = 500_000;
    let large_ontology = rows.len() > FULL_TABLEAU_CAP;
    let max_batch_module: usize = if rows.len() <= 200_000 { 32_768 } else { 8_192 };

    // Fast path for medium ontologies: when default DL budgets are active, the non-declaration
    // logical axioms sit in `EARLY_TABLEAU_MIN_AXIOMS..=FULL_TABLEAU_CAP`, and individual-class
    // pairs are bounded, try settling directly via the SROIQ(D) tableau (with CompleteAbox,
    // pseudo-model merging, model caching, and multi-threading) under a bounded work cap before
    // spending dozens of Horn upper-bound runs. Any decline falls straight through below.
    if private.is_none()
        && allow_tableau
        && (subset.is_some()
            || (triggers.len() > 4
                && (rows.len() >= EARLY_TABLEAU_MIN_AXIOMS || triggers.len() >= 16)))
        && individuals.len().saturating_mul(low_tax.nodes().len()) <= EARLY_TABLEAU_IND_PAIR_CAP
    {
        let mut logical_rows: Vec<&K> = Vec::new();
        let mut non_decl_count = 0usize;
        let mut over_cap = false;
        for (i, &ax) in rows.iter().enumerate() {
            if i.is_multiple_of(RANGE_POLL_STEP) {
                poll(limits)?;
            }
            if logical(ax) && !eliminated_datatypes.contains(&i) {
                if !matches!(ax, K::Declaration(_)) {
                    non_decl_count += 1;
                    if non_decl_count > FULL_TABLEAU_CAP {
                        over_cap = true;
                        break;
                    }
                }
                if logical_rows.len() == logical_rows.capacity() {
                    retry.prepare(&mut saved_low, || s.reserve(&mut logical_rows, 1))?;
                }
                logical_rows.push(ax);
            }
        }
        if !over_cap
            && (subset.is_some()
                || non_decl_count >= EARLY_TABLEAU_MIN_AXIOMS
                || triggers.len() >= 16)
        {
            let accepted = subset.as_deref().unwrap_or(&base);
            let par = ParallelAdmit::new(session, retained);
            let early_ans = match with_work(&effort.tableau_work, EARLY_TABLEAU_WORK, |work| {
                tableau::settle_full_par(
                    &logical_rows,
                    &low_tax,
                    &low_rows,
                    &individuals,
                    &low_types,
                    None,
                    None,
                    work,
                    (par.threads > 1).then_some(&par),
                    &s,
                )
            }) {
                Ok(ans) => {
                    par.sync_peak(session);
                    ans
                }
                Err(Error::Memory { .. }) => {
                    par.sync_peak(session);
                    None
                }
                Err(e) => {
                    par.sync_peak(session);
                    meter.free(vec_bytes(&logical_rows));
                    return Err(e);
                }
            };
            meter.free(vec_bytes(&logical_rows));
            drop(logical_rows);
            match early_ans {
                Some(tableau::FullAnswer::Inconsistent(tests)) => {
                    effort.tableau = tests;
                    retire_lower(saved_low, limits);
                    meter.free(
                        low_tax
                            .estimated_bytes()
                            .saturating_add(closure_bytes(&low_rows))
                            .saturating_add(vec_bytes(&low_types)),
                    );
                    drop((low_tax, low_rows, low_types));
                    let unsat_ax = [K::SubClassOf(thing(), nothing())];
                    let Some((answer, false, tax, stats, with)) =
                        run_on(accepted, &lower, &unsat_ax, true, &mut effort.runs)?
                    else {
                        return Ok(None);
                    };
                    return finish(sat, answer, false, tax, stats, with);
                }
                Some(tableau::FullAnswer::Consistent(mut proved, tests)) => {
                    effort.tableau = tests;
                    let before_heap = heap(&proved);
                    sort(&mut proved, limits)?;
                    proved.dedup();
                    let after_heap = heap(&proved);
                    meter.free(before_heap.saturating_sub(after_heap));
                    if (!proved.is_empty() || saved_low.is_none())
                        && let Some(answer) = (publish::Settlement {
                            low: &low_tax,
                            names: &individuals,
                            types: &low_types,
                            proved: &proved,
                        })
                        .publish(
                            sat,
                            roles.take(),
                            rows,
                            session,
                            retained,
                            start,
                            &s,
                        )?
                    {
                        return Ok(Some(answer));
                    }
                    meter.free(
                        low_tax
                            .estimated_bytes()
                            .saturating_add(closure_bytes(&low_rows))
                            .saturating_add(vec_bytes(&low_types)),
                    );
                    if proved.is_empty()
                        && let Some((answer, stats, with)) = saved_low.take()
                    {
                        drop((low_rows, low_types));
                        return finish(sat, answer, true, low_tax, stats, with);
                    }
                    retire_lower(saved_low, limits);
                    drop((low_tax, low_rows, low_types));
                    let Some((answer, true, tax, stats, with)) =
                        run_on(accepted, &lower, &proved, true, &mut effort.runs)?
                    else {
                        return Ok(None);
                    };
                    return finish(sat, answer, true, tax, stats, with);
                }
                None => {}
            }
        } else {
            meter.free(vec_bytes(&logical_rows));
            drop(logical_rows);
        }
    }

    // A decline cannot turn a partial lower bound into an exact answer.
    if subset.is_some() {
        return Ok(None);
    }

    // Many negative universal restrictions (e.g. `A ≡ ∀r.B`) interact with non-functional
    // Horn existentials so plain/split/mode-0/1 upper bounds consistently collapse; skip
    // directly to mode-2 guarded bounds (which guard all Horn existentials) first.
    let neg_univ_heavy = guardable
        && retry
            .prepare(&mut saved_low, || {
                #[cfg(test)]
                tests::pressure(tests::Stage::NegUniversals, &s)?;
                ScanStop::finish(has_many_neg_universals(&triggers, 16, &s))
            })?
            .unwrap_or(false);

    // the upper bounds, one for each pick until the picks repeat. Skip plain upper
    // bounds when the ontology is guardable and carries a positive at-most restriction
    // of two or more alongside an exact or at-least restriction of two or more on the
    // same property, since plain bounds (`≤n` → `≤1`) collapse those classes and split
    // bounds below handle them directly, or when negative universals dominate.
    let mut uppers: Vec<Upper> = Vec::new();
    // A single choice of filler under a universal can make thousands
    // of otherwise independent classes empty. Try assigning choices by
    // profile first when these restrictions dominate a large terminology.
    let guard_universals = allow_tableau
        && guardable
        && !counted_pair
        && !neg_univ_heavy
        && prefer_universal_profiles(universal_choices, triggers.len());
    let skip_plain_uppers = assigned_only || counted_pair || neg_univ_heavy || guard_universals;
    // A global choice for a domain or range constrains every endpoint
    // alike. With a large ABox and many such choices, first try the
    // bounds that respect each endpoint's known types.
    let prefer_profiles = large_ontology
        && guardable
        && individuals.len() >= 256
        && role_choices >= 64
        && role_choices >= triggers.len().div_ceil(2);
    let mut picks = usize::from(
        private.is_none()
            && !skip_plain_uppers
            && !prefer_profiles
            && !retry
                .prepare(&mut saved_low, || {
                    ScanStop::finish(enumeration_refutes_plain(rows, &triggers, &s))
                })?
                .unwrap_or(false),
    );
    let mut pick = 0;
    let medium_plain = large_ontology && rows.len() <= 40_960 && plain_roles && allow_tableau;

    let mut last_open = None;
    let mut plain_consec_rejected = 0usize;
    let mut seen_plain = SeenUppers::new(&meter);
    while pick < picks {
        let Some((mut owned, width)) = retry.prepare(&mut saved_low, || {
            variant(&triggers, true, pick, None, None, &s)
        })?
        else {
            break;
        };
        picks = width.clamp(1, UPPERS);
        pick += 1;
        let owned_before_heap = heap(&owned);
        let owned_before_vec = vec_bytes(&owned);
        sort(&mut owned, limits)?;
        owned.dedup();
        let owned_after_heap = heap(&owned);
        meter.free(owned_before_heap.saturating_sub(owned_after_heap));
        if !seen_plain.insert_if_new(&owned, &s)? {
            meter.free(owned_after_heap + owned_before_vec);
            drop(owned);
            continue;
        }
        // Only pair two passes the serial planner would run anyway.
        // Keep small-taxonomy early closure and profile selection intact.
        // No thread consumes a shared grant or reuses lower-bound facts.
        if pick == 1
            && picks == 2
            && !medium_plain
            && low_tax.nodes().len() > CLOSED_EARLY_NODES
            && released_lower.get() <= super::HORN_MEMORY_CEILING
            && !session.defer.get()
            && counting.get()
            && !initial_lower.get()
            && plain_pair::eligible(limits)
            && let Some((mut other, width)) = retry.prepare(&mut saved_low, || {
                variant(&triggers, true, pick, None, None, &s)
            })?
        {
            let other_bytes = heap(&other) + vec_bytes(&other);
            sort(&mut other, limits)?;
            other.dedup();
            if width == 2 && owned != other {
                let pair = plain_pair::run(
                    &base,
                    [&owned, &other],
                    &individuals,
                    seed_for(&base, true),
                    &s,
                )?;
                effort.runs += 2;
                // Both peaks may overlap. Retain only the certificates.
                let peak = pair
                    .iter()
                    .fold(vec_bytes(&pair), |n, p| n.saturating_add(p.peak));
                s.grow(peak)?;
                let mut kept = 0;
                for result in pair {
                    if let Some(up) = result.upper {
                        kept += up.bytes;
                        s.push(&mut uppers, up)?;
                    }
                }
                drop((owned, other));
                meter.free(peak - kept + other_bytes + owned_after_heap + owned_before_vec);
                break;
            }
            drop(other);
            meter.free(other_bytes);
        }
        let outcome = retry_without_lower(
            &mut saved_low,
            &released_lower,
            &s,
            |outcome| matches!(outcome, RunOutcome::Memory),
            || run_on_outcome(&base, &owned, &[], true, &mut effort.runs),
        )?;
        meter.free(owned_after_heap + owned_before_vec);
        drop(owned);
        let (up, _, tax, _, _) = match outcome {
            RunOutcome::Done(ran) if ran.1 => {
                plain_consec_rejected = 0;
                ran
            }
            RunOutcome::Done(_) | RunOutcome::Declined(_) => {
                plain_consec_rejected += 1;
                if large_ontology && uppers.is_empty() && plain_consec_rejected >= 2 {
                    break;
                }
                continue;
            }
            RunOutcome::Memory => break,
        };
        let Some(types) = retry.prepare(&mut saved_low, || {
            s.grow(tax.estimated_bytes())?;
            types(&up.sat, &tax, &individuals, false, &s)
        })?
        else {
            return Ok(None);
        };
        up.retire(limits);
        let Some(rows) = retry.prepare(&mut saved_low, || closure(&tax, false, &s))? else {
            return Ok(None);
        };
        let bytes = tax
            .estimated_bytes()
            .saturating_add(vec_bytes(&types))
            .saturating_add(closure_bytes(&rows));
        retry.prepare(&mut saved_low, || s.reserve(&mut uppers, 1))?;
        uppers.push(Upper {
            tax,
            rows,
            types,
            probed: false,
            own: false,
            direct: Box::default(),
            bytes,
        });
        // An upper bound that adds no class to a row of the lower bound and no type
        // to an individual closes the bounds, and a further pick could only repeat
        // that. The check reads every row, so only a small taxonomy makes it early.
        if pick < picks && (medium_plain || low_tax.nodes().len() <= CLOSED_EARLY_NODES) {
            let Some((now_open, now_apart)) = retry.prepare(&mut saved_low, || {
                gaps(&low_tax, &low_rows, &low_types, &uppers, &s)
            })?
            else {
                return Ok(None);
            };
            // Once a consistent pair of picks leaves almost the same
            // questions, let exact settlement handle the remainder.
            let closed = !now_apart
                && (now_open.is_empty()
                    || (medium_plain
                        && last_open.is_some_and(|prev: usize| {
                            now_open.len().saturating_mul(10) >= prev.saturating_mul(9)
                        })));
            last_open = (!now_apart).then_some(now_open.len());
            meter.free(vec_bytes(&now_open));
            drop(now_open);
            if closed {
                break;
            }
        }
    }
    drop(seen_plain);

    // refine the lower bound by the classes it proved above every disjunct of a union.
    // Without an upper bound nothing proves the ontology consistent, and the refined
    // lower bounds can still prove that it is not.
    let (mut open, mut apart) = if uppers.is_empty() {
        (Vec::new(), true)
    } else {
        let Some(found) = retry.prepare(&mut saved_low, || {
            gaps(&low_tax, &low_rows, &low_types, &uppers, &s)
        })?
        else {
            return Ok(None);
        };
        found
    };
    // the axioms that are not Horn, read as clauses once for the lower bounds
    let mut read: Option<(guarded::Clauses, Held<'_>)> = None;
    // A bottom-local axiom can be invisible to the terminology seed but
    // supply a counted or guarded lemma on the full lower bound. Check
    // that bound even after seeding. The empty delta needs no saturation.
    let refinements = if (medium_plain && guardable && !individuals.is_empty())
        || prefer_profiles
        || (allow_tableau
            && large_ontology
            && core.is_none()
            && single_counted_refinement(counted_pair, refined_unions, lower_bytes.get()))
    {
        1
    } else {
        ROUNDS
    };
    for round in 0..refinements {
        if open.is_empty() && !apart {
            break;
        }
        // Build the delta and any first-round clause cache together. A
        // failed attempt must drop both before the meter rolls back.
        let Some((more, clauses)) = retry.prepare(&mut saved_low, || {
            let common = Common {
                tax: &low_tax,
                rows: &low_rows,
                names: &individuals,
                types: &low_types,
                s: &s,
                stopped: RefCell::new(None),
            };
            let Some((refined, _)) = variant(&triggers, false, 0, Some(&common), None, &s)? else {
                return Ok(None);
            };
            let Some(mut refined) = split::counts(rows, refined, &low_tax, &low_rows, &s)? else {
                return Ok(None);
            };
            // The clauses that are Horn, which the ontology entails as it entails the axioms
            // they were read from, and the lemmas of the clauses that are not.
            let clauses = if round == 0 {
                let mark = meter.mark();
                let clauses = guarded::clauses(&triggers, guarded::Deep::Nested, &s);
                let held = Held {
                    meter: &meter,
                    bytes: meter.mark().saturating_sub(mark),
                };
                clauses?.map(|clauses| (clauses, held))
            } else {
                None
            };
            if let Some((read, _)) = clauses.as_ref().or(read.as_ref()) {
                if round == 0 {
                    for (i, k) in read.horn.iter().enumerate() {
                        if i.is_multiple_of(64) {
                            poll(limits)?;
                        }
                        s.grow(dl_reduce::axiom_retained_heap_bytes(k))?;
                        s.push(&mut refined, k.clone())?;
                    }
                }
                #[cfg(test)]
                tests::pressure(tests::Stage::Refinement, &s)?;
                let mut lemma_axioms: Vec<&K> = Vec::new();
                let mut lemma_axioms_held = Held::new(&meter);
                lemma_axioms_held.reserve_vec(
                    &mut lemma_axioms,
                    base.len().saturating_add(lower.len()),
                    &s,
                )?;
                lemma_axioms.extend(base.iter().copied());
                lemma_axioms.extend(lower.iter());
                let lemmas =
                    guarded::lemmas(read, &lemma_axioms, &triggers, &common, refined.len(), &s)?;
                drop(lemma_axioms);
                drop(lemma_axioms_held);
                if let Some(lemmas) = lemmas {
                    lemmas.transfer_into(&mut refined, &s)?;
                }
            }
            // a lower bound keeps what the earlier ones held, so that the bounds only grow
            let refined_bytes = heap(&refined).saturating_add(vec_bytes(&refined));
            let have_bytes = lower.len().saturating_mul(size_of::<&K>());
            s.grow(have_bytes)?;
            let mut have: Vec<&K> = lower.iter().collect();
            sort(&mut have, limits)?;
            let mut more: Vec<K> = Vec::new();
            for k in refined {
                if !s.spend_with_poll_interval(1, 64)? {
                    return Ok(None);
                }
                if already_entailed_by_low(&k, &low_tax, &low_rows) {
                    continue;
                }
                if have.binary_search(&&k).is_err() {
                    s.grow(dl_reduce::axiom_retained_heap_bytes(&k))?;
                    s.push(&mut more, k)?;
                }
            }
            drop(have);
            sort(&mut more, limits)?;
            more.dedup();
            meter.free(refined_bytes.saturating_add(have_bytes));
            Ok(Some((more, clauses)))
        })?
        else {
            return Ok(None);
        };
        if round == 0 {
            read = clauses;
        }
        if more.is_empty() {
            break;
        }
        // a refinement whose run gives no answer is left out, and the bounds go on from
        // the lower bound in hand
        let continued = match saved_low.take() {
            Some((low, _, _)) if warm && horn_delta::eligible(&low, &s, live_bytes(&meter)) => {
                effort.runs += 1;
                match horn_delta::extend(low, &base, &lower, &more, session, retained, &s) {
                    Err(Error::Memory { .. }) => None,
                    r => r?,
                }
            }
            other => {
                retire_lower(other, limits);
                None
            }
        };
        let next = match continued {
            Some(ran) => Some(ran),
            None => run(&lower, &more, true, &mut effort.runs)?,
        };
        let Some((next, consistent, tax, stats, with)) = next else {
            meter.free(heap(&more) + vec_bytes(&more));
            break;
        };
        if !consistent {
            // a model of the ontology would be a model of this bound, so no upper bound
            // can have had one, and the call declines if one claims to
            debug_assert!(
                uppers.is_empty(),
                "a refined lower bound is inconsistent beside a consistent upper bound"
            );
            if !uppers.is_empty() {
                return Ok(None);
            }
            return finish(sat, next, false, tax, stats, with);
        }
        s.grow(tax.estimated_bytes())?;
        let Some(next_types) = types(&next.sat, &tax, &individuals, false, &s)? else {
            return Ok(None);
        };
        // A refined lower bound may already be the final answer. Its
        // live state is charged to the meter, including while trying a
        // split. Leave at least three quarters of the budget for those
        // attempts and avoid changing the schedule of bounded callers.
        let retain_refined = limits.charge.is_none()
            && limits.deadline.is_none()
            && limits.cancelled.is_none()
            && limits.dl_work.is_none()
            && limits.dl_attempt_work.is_none()
            && limits.dl_attempt_width.is_none()
            && limits.horn_memory.is_none()
            && next.held.bytes <= 768 << 20
            && limits.max_memory.is_some_and(|m| {
                m >= super::HORN_MEMORY_CEILING.saturating_mul(2) && live_bytes(&meter) <= m / 4
            });
        drop(roles.take());
        roles = capture(&next)?;
        lower_bytes.set(lower_bytes.get().max(next.held.bytes));
        saved_low = if (warm
            && round + 1 < refinements
            && horn_delta::eligible(&next, &s, live_bytes(&meter)))
            || retain_refined
            || can_keep_low(next.held.bytes, &meter)
        {
            Some((next, stats, with))
        } else {
            next.retire(limits);
            None
        };
        let Some(rows) = retry.prepare(&mut saved_low, || closure(&tax, false, &s))? else {
            return Ok(None);
        };
        let prev_nodes = low_tax.nodes().len();
        let prev_edges: usize = low_rows.above.iter().map(|r| r.len()).sum();
        let prev_types = low_types.len();
        let next_edges: usize = rows.above.iter().map(|r| r.len()).sum();
        meter.free(
            low_tax
                .estimated_bytes()
                .saturating_add(closure_bytes(&low_rows))
                .saturating_add(vec_bytes(&low_types)),
        );
        for (i, k) in more.into_iter().enumerate() {
            if i.is_multiple_of(64) {
                poll(limits)?;
            }
            if lower.len() == lower.capacity() {
                retry.prepare(&mut saved_low, || s.reserve(&mut lower, 1))?;
            }
            lower.push(k);
        }
        low_tax = tax;
        low_rows = rows;
        low_types = next_types;
        if uppers.is_empty() {
            let grew = low_tax.nodes().len() != prev_nodes
                || next_edges != prev_edges
                || low_types.len() != prev_types;
            if !grew {
                break;
            }
            continue;
        }
        let Some((now_open, now_apart)) = retry.prepare(&mut saved_low, || {
            gaps(&low_tax, &low_rows, &low_types, &uppers, &s)
        })?
        else {
            return Ok(None);
        };
        let progress = now_open.len() < open.len() || (apart && !now_apart);
        meter.free(vec_bytes(&open));
        open = now_open;
        apart = now_apart;
        if !progress {
            break;
        }
    }
    drop(read);
    if warm
        && saved_low
            .as_ref()
            .is_some_and(|(low, _, _)| limits.horn_memory.is_some() || low.held.bytes > 768 << 20)
    {
        let (low, _, _) = saved_low.take().unwrap();
        let bytes = low.held.bytes;
        low.retire(limits);
        released_lower.set(bytes);
    }
    meter.free(vec_bytes(&open));
    drop(open);

    // The lower bound is final; fold the plain upper bounds into one compact
    // intersection and release their taxonomies and closures before split and guarded
    // runs start.
    let mut cap = Cap::new(low_tax.nodes().len(), &s)?;
    for up in uppers.drain(..) {
        let bytes = up.bytes;
        let ok = cap.fold(&up, &low_tax, &low_rows, &low_types, &s)?;
        drop(up);
        meter.free(bytes);
        if !ok {
            return Ok(None);
        }
    }
    meter.free(vec_bytes(&uppers));
    drop(uppers);
    let probes = effort.probes;
    if !cap.restrict_probes(probes, &low_tax, &s)? {
        return Ok(None);
    }

    // The open work that the batched settlement of a large ontology takes over from the
    // guarded bounds: the classes that every bound leaves unsatisfiable, and the rows and
    // types that the bounds still add.
    const SETTLES_UNSAT: usize = 512;
    const SETTLES_PAIRS: usize = 1024;
    let settles = |cap: &Cap| {
        let work = cap.open_work();
        cap.count > 0 && work.0 <= SETTLES_UNSAT && work.2.saturating_add(work.3) <= SETTLES_PAIRS
    };
    // Split bounds, when the bounds leave a class open or the types of an individual
    // apart and an at-most restriction of two or more stands in a positive position.
    // Such a bound keeps a class with an exact cardinality of two or more satisfiable.
    let split_round = |cap: &mut Cap, runs: &mut usize| -> Result<(), Error> {
        let retry_uncached = Cell::new(false);
        let cached_picks = Cell::new(0usize);
        let round = |cap: &mut Cap, runs: &mut usize, cache: bool| -> Result<Option<()>, Error> {
            let Some(slots) = split::slots(&triggers, &s)? else {
                return Ok(None);
            };
            if private.is_none()
                && slots.is_empty()
                && (neg_univ_heavy
                    // With many individuals and no consistent global choice,
                    // reserve the remaining work for profile-specific picks.
                    || (cap.count == 0 && individuals.len() >= 256)
                    || (large_ontology
                        && cap.count == 0
                        && ScanStop::finish(has_many_neg_universals(&triggers, 4, &s))?
                            .unwrap_or(false)))
            {
                return Ok(None);
            }
            let mut expanded = MeteredAxioms::new(&meter);
            let guarded;
            let trigger_count = triggers.len();
            let triggers = if slots.is_empty() {
                triggers.as_slice()
            } else {
                let Some(mapped) = split::guarded_unions(&triggers, &mut expanded, &s)? else {
                    return Ok(None);
                };
                guarded = mapped;
                guarded.as_slice()
            };
            let allow_dr_unions = !slots.is_empty() || rows.len() > FULL_TABLEAU_CAP;
            let Some(heads) = split::heads(triggers, !slots.is_empty(), allow_dr_unions, &s)?
            else {
                return Ok(None);
            };
            if private.is_none() && slots.is_empty() && heads.is_empty() {
                return Ok(None);
            }

            // The bound holds the last lower bound, as a guarded bound does, so that a
            // class that the lower bound proves below the head of a guarded inclusion
            // is below it in every model of the bound.
            // W includes every witness *before* computing the marks, even
            // on a cache rebuild. Anonymous witnesses receive all marks
            // and are projected away by fold_sat's named traversal.
            let mut anonymous = Vec::new();
            let mut held = Vec::new();
            let templates = if let Some(plan) = &private
                && cache
                && plain_roles
                && only_enumerations
                && plan.repeats()
            {
                retry_uncached.set(true);
                let Some(w) = ScanStop::finish(plan.templates(base.len(), &s))? else {
                    return Ok(None);
                };
                Some(w)
            } else {
                None
            };
            let witnesses = if let Some(plan) = &private
                && templates.is_none()
            {
                let Some(made) = ScanStop::finish(plan.witnesses(&s))? else {
                    return Ok(None);
                };
                made
            } else {
                Vec::new()
            };
            let Some(total) = base
                .len()
                .checked_add(templates.as_ref().map_or(witnesses.len(), |w| w.len()))
                .and_then(|n| n.checked_add(lower.len()))
            else {
                return Ok(None);
            };
            let nameless = if let Some(plan) = &private {
                s.reserve(&mut held, total)?;
                s.reserve(&mut anonymous, plan.groups)?;
                for &k in &base {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    held.push(k);
                }
                if let Some(w) = &templates {
                    if ScanStop::finish(w.append(&mut held, &mut anonymous, &s))?.is_none() {
                        return Ok(None);
                    }
                } else {
                    for k in &witnesses {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        if let K::ClassAssertion(C::Class(_), w) = k {
                            anonymous.push(w);
                        }
                        held.push(k);
                    }
                }
                for k in &lower {
                    if !s.spend(1)? {
                        return Ok(None);
                    }
                    held.push(k);
                }
                &anonymous
            } else {
                s.grow(total * size_of::<&K>())?;
                held = Vec::with_capacity(total);
                held.extend(base.iter().copied());
                held.extend(lower.iter());
                &nameless
            };
            let Some(mut plain) = split::plain(
                &slots,
                &heads,
                &held,
                total - lower.len(),
                triggers,
                &low_tax,
                &low_rows,
                &individuals,
                &low_types,
                &s,
            )?
            else {
                return Ok(None);
            };
            if refined_unions
                && !plain.isolate_results(&held, triggers, low_rows.top as usize, &s)?
            {
                return Ok(None);
            }
            let before_groups = meter.mark();
            if cache && low_tax.nodes().len() >= MIN_CLASSES && !plain.prepare_groups(&s)? {
                return Ok(None);
            }
            // Preparation can decline its optional grant and still succeed.
            // Only an admitted recipe table can free space on a second pass.
            let grouped = meter.mark() > before_groups;
            retry_uncached.set(grouped || templates.is_some());
            // a guarded union takes a disjunct by an order that each bound moves
            let orders = if split::covers(&heads) {
                split::COVERS
            } else {
                1
            };
            let paired = if triggers.len() > trigger_count {
                let Some(masks) = split::property_masks(&held, &heads, &s)? else {
                    return Ok(None);
                };
                if !s.spend(heads.len())? {
                    return Ok(None);
                }
                masks[0].iter().any(|&b| b).then_some(masks)
            } else {
                None
            };
            let mut seen_split = SeenUppers::<Option<usize>>::new(&meter);
            // Keep the full cache for ordinary picks. On large assertion
            // graphs root alternates would bypass it, so partition the
            // terminology after the first class-only upper instead.
            let local = cache
                && limits.charge.is_none()
                && plain_roles
                && only_enumerations
                && held.len() >= 150_000
                && low_tax.nodes().len() >= 1024;
            let partitioned = local && individuals.len() >= 1024;
            let mut pre_assertions = private_abox::Assertions::default();
            let pre_base_marked = if local
                && !partitioned
                && limits.max_memory.is_none_or(|m| beside(&meter) <= m / 2)
            {
                let start_mark = meter.mark();
                match split::marked_bound(
                    &held,
                    &[],
                    &slots,
                    &plain,
                    None,
                    &individuals,
                    &low_types,
                    nameless,
                    templates.as_ref(),
                    &mut pre_assertions,
                    &s,
                ) {
                    Ok(Some(bm)) => Some(bm),
                    Ok(None) | Err(Error::Memory { .. }) => {
                        drop(pre_assertions);
                        meter.settle(start_mark, 0, 0);
                        None
                    }
                    Err(e) => return Err(e),
                }
            } else {
                None
            };
            let local_base = OnceCell::new();
            let mut pre_base_loc = None;
            let mut pre_base_loc_tried = false;
            // Lazily cache the invariant marked base/class/individual axioms across split
            // picks without `root_alt` when headroom permits, avoiding rescanning the full
            // base ontology and regenerating class/individual marks on every split run.
            let mut base_marked: Option<(split::Marked<'_>, usize)> = None;
            let mut cache_base_marked = cache && limits.charge.is_none();
            let mut run_split = |pick: usize,
                                 variant_pick: usize,
                                 shun: Option<&[u64]>,
                                 variant_shun: Option<&[u64]>,
                                 global_rot: Option<split::RotSpec<'_>>,
                                 root_alt_mode: Option<split::RootAltPick<'_>>,
                                 cap: &mut Cap,
                                 runs: &mut usize|
             -> Result<SplitRun, Error> {
                // A root alternate can rebuild the entire marked private upper.
                // Once only a few class pairs remain, check them on the original
                // ontology even if the last split narrowed the bound.
                if private.is_some() && root_alt_mode.is_some() && cap.small_private_remainder() {
                    return Ok(SplitRun::Stop);
                }
                if large_ontology
                    && cap.extra_types.is_some()
                    && small_mixed_remainder(cap.split, cap.open_work())
                    && limits.charge.is_none()
                    && limits.deadline.is_none()
                    && limits.cancelled.is_none()
                    && limits.dl_work.is_none()
                    && limits.dl_attempt_work.is_none()
                    && limits.dl_attempt_width.is_none()
                {
                    return Ok(SplitRun::Stop);
                }
                // Once only a handful of class pairs survive several
                // splits, try the existing exact module settlement. A
                // refusal leaves every open pair for the fallback.
                if large_ontology
                    && triggers.len() > 64
                    && cap.small_class_remainder(!slots.is_empty(), refined_unions)
                {
                    return Ok(SplitRun::Stop);
                }
                // Arm the retry before building even the first pick buffer.
                // Disarm it below before the cap can change.
                retry_uncached.set(
                    grouped || partitioned || pre_base_marked.is_some() || templates.is_some(),
                );
                let mut alt_held = Held::new(&meter);
                let mut alt_zones = Vec::new();
                if root_alt_mode.is_some() {
                    alt_held.reserve_vec(&mut alt_zones, heads.len(), &s)?;
                    if !s.spend(heads.len().saturating_mul(2))? {
                        return Ok(SplitRun::Stop);
                    }
                }
                let parted_root = root_alt_mode.map(|mode| (mode, &mut alt_zones));
                let Some(parted) = split::parted(
                    triggers,
                    &slots,
                    &heads,
                    &plain,
                    pick,
                    shun.map(|bits| (&low_tax, &low_rows, bits)),
                    global_rot,
                    parted_root,
                    allow_dr_unions,
                    &s,
                )?
                else {
                    return Ok(SplitRun::Stop);
                };
                if root_alt_mode.is_some() && !alt_zones.iter().any(|&b| b) {
                    meter.free(heap(&parted) + vec_bytes(&parted));
                    drop(parted);
                    return Ok(SplitRun::Duplicate {
                        width: 1,
                        folded_unsat: None,
                    });
                }
                #[cfg(test)]
                tests::pressure(tests::Stage::Split, &s)?;
                s.grow(parted.len() * size_of::<&K>())?;
                let refs: Vec<&K> = parted.iter().collect();
                let Some((mut owned, width)) = variant(
                    &refs,
                    true,
                    variant_pick,
                    None,
                    variant_shun.map(|bits| (&low_tax, &low_rows, bits)),
                    &s,
                )?
                else {
                    return Ok(SplitRun::Stop);
                };
                meter.free(refs.len() * size_of::<&K>() + heap(&parted) + vec_bytes(&parted));
                drop(refs);
                drop(parted);
                let owned_before_heap = heap(&owned);
                let owned_before_vec = vec_bytes(&owned);
                sort(&mut owned, limits)?;
                owned.dedup();
                let owned_after_heap = heap(&owned);
                meter.free(owned_before_heap.saturating_sub(owned_after_heap));
                // A failed fold leaves the slot empty. Record the count only
                // after a successful fold so rotations can apply their own threshold.
                let folded_unsat = if root_alt_mode.is_none() {
                    match seen_split.entry(&owned, &s)? {
                        UpperEntry::New(slot) => slot,
                        UpperEntry::Duplicate(folded_unsat) => {
                            meter.free(owned_after_heap + owned_before_vec);
                            drop(owned);
                            return Ok(SplitRun::Duplicate {
                                width,
                                folded_unsat,
                            });
                        }
                    }
                } else {
                    None
                };
                let root_alt_cfg = if root_alt_mode.is_some() {
                    let n = low_tax.nodes().len();
                    alt_held.grow(n.saturating_mul(2), &s)?;
                    if !s.spend(n.saturating_mul(2))? {
                        return Ok(SplitRun::Stop);
                    }
                    let mut open_nodes = vec![false; n];
                    for (x, slot) in cap.extras.iter().enumerate() {
                        if !s.spend(1)? {
                            return Ok(SplitRun::Stop);
                        }
                        if x != low_rows.bottom as usize
                            && x != low_rows.top as usize
                            && slot.as_ref().is_none_or(|v| !v.is_empty())
                        {
                            open_nodes[x] = true;
                        }
                    }
                    let mut open_ancestors = open_nodes.clone();
                    for (x, &is_open) in open_nodes.iter().enumerate() {
                        if !s.spend(1)? {
                            return Ok(SplitRun::Stop);
                        }
                        if is_open {
                            for &m in low_rows.above[x].iter() {
                                if !s.spend(1)? {
                                    return Ok(SplitRun::Stop);
                                }
                                open_ancestors[m as usize] = true;
                            }
                        }
                    }
                    Some(split::RootAlt {
                        alt_zones,
                        open_nodes,
                        open_ancestors,
                    })
                } else {
                    None
                };
                // A projected module needs the marks of this pick and the
                // base together. Keep that path independent of the cache.
                let cached = root_alt_cfg.is_none()
                    && !(plain_roles && only_enumerations)
                    && cache_base_marked
                    && (base_marked.is_some()
                        || limits.max_memory.is_none_or(|m| beside(&meter) <= m / 2));
                let (outcome, classes_only) = loop {
                    if partitioned
                        && cap.count > 0
                        && !cap.apart()
                        && local_base.get().is_none()
                        && limits.max_memory.is_none_or(|m| beside(&meter) <= m / 2)
                    {
                        let built =
                            split::LocalBase::build(&held, &slots, &plain, cap, &low_rows, &s)?;
                        let _ = local_base.set(built);
                    }
                    let want_mod = cap.count > 0 && !cap.apart();
                    let inputs = if let Some(bm) = pre_base_marked.as_ref()
                        && root_alt_cfg.is_none()
                    {
                        let Some(picked) =
                            split::marked_inputs(&[], &owned, &slots, &plain, None, &s)?
                        else {
                            meter.free(owned_after_heap + owned_before_vec);
                            return Ok(SplitRun::Stop);
                        };
                        Some((bm, picked, None))
                    } else if let Some(Some(partition)) = local_base.get()
                        && want_mod
                    {
                        partition
                            .delta(&owned, &slots, &plain, root_alt_cfg.as_ref(), &s)?
                            .map(|picked| (&partition.fixed, picked, Some(partition)))
                    } else {
                        None
                    };
                    if let Some((bm, picked, partition)) = inputs {
                        let bytes = heap(&picked.owned)
                            + vec_bytes(&picked.owned)
                            + vec_bytes(&picked.kept);
                        if !want_mod {
                            let outcome = run_on_sat_outcome(
                                &bm.kept,
                                &picked.kept,
                                &bm.owned,
                                &picked.owned,
                                0,
                                runs,
                            )?;
                            drop(picked);
                            meter.free(bytes);
                            break (outcome, false);
                        }
                        if !pre_base_loc_tried {
                            pre_base_loc_tried = true;
                            let mut given: Vec<&K> = Vec::new();
                            let mut given_held = Held::new(&meter);
                            if given_held
                                .reserve_vec(&mut given, bm.kept.len() + bm.owned.len(), &s)
                                .is_ok()
                            {
                                let mut scan = TerminologyScan { limits, steps: 0 };
                                for ax in bm.kept.iter().copied().chain(bm.owned.iter()) {
                                    scan.step()?;
                                    if !assertion(ax)
                                        && !members_typed(ax)
                                        && enumerated(ax).is_none()
                                    {
                                        given.push(ax);
                                    }
                                }
                                match ScanStop::finish(bottom::Index::build(&given, &s)) {
                                    Ok(ix) => pre_base_loc = ix,
                                    Err(Error::Memory { .. }) => {}
                                    Err(e) => return Err(e),
                                }
                            }
                        }
                        let mut generated = MeteredAxioms::new(&meter);
                        let mut groups = None;
                        if let Some(partition) = partition {
                            groups = ScanStop::finish(split::Groups::new(
                                &plain,
                                root_alt_cfg.as_ref(),
                                Some(&partition.affected),
                                &s,
                            ))?;
                        }
                        let module_outcome = if (partition.is_none() || groups.is_some())
                            && let Some(loc) = pre_base_loc.as_ref()
                            && let Some((module, names)) = match open_split_module_cached(
                                loc,
                                groups.as_mut(),
                                &mut generated,
                                &picked.kept,
                                &picked.owned,
                                &enumerations,
                                cap,
                                &low_tax,
                                &s,
                            ) {
                                Ok(m) => m,
                                Err(Error::Memory { .. }) => None,
                                Err(e) => return Err(e),
                            } {
                            let outcome = run_on_sat_outcome(
                                &module,
                                &[],
                                names.as_slice(),
                                &[],
                                names.len() - enumerations.len(),
                                runs,
                            )?;
                            Some(outcome)
                        } else {
                            None
                        };
                        drop(picked);
                        meter.free(bytes);
                        if let Some(outcome) = module_outcome {
                            break (outcome, true);
                        }
                    }
                    if cached && cache_base_marked {
                        let start_mark = meter.mark();
                        let cached_before = base_marked.as_ref().map_or(0, |(_, bytes)| *bytes);
                        let mut try_cached = || -> Result<Option<RunSatOutcome<'_>>, Error> {
                            if base_marked.is_none() {
                                let Some(bm) = split::marked(
                                    &held,
                                    &[],
                                    &slots,
                                    &plain,
                                    None,
                                    &individuals,
                                    &low_types,
                                    nameless,
                                    &s,
                                )?
                                else {
                                    return Ok(None);
                                };
                                base_marked = Some((bm, meter.mark() - start_mark));
                            }
                            let (bm, _) = base_marked.as_ref().unwrap();
                            let Some(picked) =
                                split::marked_inputs(&[], &owned, &slots, &plain, None, &s)?
                            else {
                                return Ok(None);
                            };
                            let answer = run_on_sat_outcome(
                                &bm.kept,
                                &picked.kept,
                                &bm.owned,
                                &picked.owned,
                                0,
                                runs,
                            )?;
                            meter.free(
                                heap(&picked.owned)
                                    + vec_bytes(&picked.owned)
                                    + vec_bytes(&picked.kept),
                            );
                            Ok(Some(answer))
                        };
                        match try_cached() {
                            Ok(Some(RunSatOutcome::Memory)) | Err(Error::Memory { .. }) => {
                                cache_base_marked = false;
                                drop(base_marked.take());
                                meter.settle(start_mark, cached_before, 0);
                                continue;
                            }
                            Ok(Some(outcome)) => break (outcome, false),
                            Ok(None) => return Ok(SplitRun::Stop),
                            Err(e) => return Err(e),
                        }
                    }
                    let mut assertions = private_abox::Assertions::default();
                    let Some(marked) = split::marked_bound(
                        &held,
                        &owned,
                        &slots,
                        &plain,
                        root_alt_cfg.as_ref(),
                        &individuals,
                        &low_types,
                        nameless,
                        templates.as_ref(),
                        &mut assertions,
                        &s,
                    )?
                    else {
                        meter.free(owned_after_heap + owned_before_vec);
                        return Ok(SplitRun::Stop);
                    };
                    let module = if plain_roles && only_enumerations {
                        match open_split_module(&marked, &enumerations, cap, &low_tax, &s) {
                            Ok(m) => m,
                            Err(Error::Memory { .. }) => None,
                            Err(e) => return Err(e),
                        }
                    } else {
                        None
                    };
                    let classes_only = module.is_some();
                    let outcome = match &module {
                        Some((module, names)) => run_on_sat_outcome(
                            module,
                            &[],
                            names.as_slice(),
                            &[],
                            names.len() - enumerations.len(),
                            runs,
                        )?,
                        None => run_on_sat_outcome(&marked.kept, &[], &marked.owned, &[], 0, runs)?,
                    };
                    drop(module);
                    meter.free(
                        heap(&marked.owned) + vec_bytes(&marked.owned) + vec_bytes(&marked.kept),
                    );
                    drop(marked);
                    meter.free(assertions.bytes());
                    break (outcome, classes_only);
                };
                meter.free(owned_after_heap + owned_before_vec);
                drop(owned);
                if retry_uncached.get() {
                    admit(!matches!(outcome, RunSatOutcome::Memory), limits)?;
                }
                let up = match outcome {
                    RunSatOutcome::Done(up, true) => up,
                    RunSatOutcome::Done(_, false) if trial.is_some() && cap.count == 0 => {
                        if let (Some(t), Some(plan)) = (trial, &private) {
                            t.clash.set(plan.can_retry());
                        }
                        return Ok(SplitRun::Stop);
                    }
                    RunSatOutcome::Done(_, false) | RunSatOutcome::Declined => {
                        return Ok(SplitRun::Ran {
                            width,
                            folded: false,
                            shrunk: false,
                            this_unsat: usize::MAX,
                        });
                    }
                    RunSatOutcome::Memory => {
                        return Ok(SplitRun::Stop);
                    }
                };
                if private.is_some()
                    && cap.count == 0
                    && (classes_only
                        || !split_top_ready(&up.sat, limits)?
                        || up.sat.is_bottom(index::TOP))
                {
                    up.retire(limits);
                    return Ok(SplitRun::Stop);
                }
                // the bound proves the ontology consistent from a model with an element
                // of a probe, which an ontology without an individual needs
                if up
                    .sat
                    .met_class_ex(&guarded::probe(crate::vocab::OWL_THING))
                    .is_some_and(|e| {
                        up.sat.is_bottom(e)
                            || (private.is_some() && cap.count == 0 && !started(&up.sat, e))
                    })
                {
                    up.retire(limits);
                    return Ok(SplitRun::Ran {
                        width,
                        folded: false,
                        shrunk: false,
                        this_unsat: usize::MAX,
                    });
                }
                let before_count = cap.count;
                let before_work = cap.open_work();
                retry_uncached.set(false);
                let this_unsat = cap.fold_sat(
                    &up.sat,
                    &low_tax,
                    &low_rows,
                    if classes_only { &[] } else { &individuals },
                    if classes_only { &[] } else { &low_types },
                    true,
                    true,
                    classes_only,
                    None,
                    &s,
                )?;
                up.retire(limits);
                let Some(this_unsat) = this_unsat else {
                    return Ok(SplitRun::Stop);
                };
                if !cap.restrict_probes(probes, &low_tax, &s)? {
                    return Ok(SplitRun::Stop);
                }
                if let Some(slot) = folded_unsat {
                    *slot = Some(this_unsat);
                }
                cap.split += 1;
                retry_uncached.set(
                    grouped || partitioned || pre_base_marked.is_some() || templates.is_some(),
                );
                let after_work = cap.open_work();
                let shrunk = before_count == 0
                    || after_work.0 < before_work.0
                    || after_work.1 < before_work.1
                    || after_work.2 < before_work.2
                    || after_work.3 < before_work.3;
                Ok(SplitRun::Ran {
                    width,
                    folded: true,
                    shrunk,
                    this_unsat,
                })
            };
            let closed = |cap: &Cap| cap.count > 0 && !cap.apart() && !cap.has_open();
            let mut picks = 1;
            let mut pick = 0;
            let initial_picks = if paired.is_some() || !split::covers(&heads) {
                UPPERS
            } else {
                2
            };
            let mut stalled_split = false;
            let mut best_pick = 0usize;
            let mut best_unsat = usize::MAX;
            let mut best_width = 1usize;
            let mut unsat_no_shrink = 0usize;
            let mut consec_unfolded = 0usize;
            // First run `0..initial_picks`, and if many classes remain `unsat_in_all`,
            // advance through phase-breaking cover picks (`pick >= 2`) until `unsat_in_all`
            // drops to 0 or plateaus, tracking `best_pick` (the pick with the fewest
            // bottom-collapsed classes) so shunning flips open unions without re-triggering
            // unrelated cross-union clashes.
            while pick < picks {
                let need_unsat_break =
                    split::covers(&heads) && cap.count > 0 && cap.open_work().0 > 0;
                // A root alternate cannot change a witness or an individual. If
                // the best order used a property mask, try its bare global
                // default before phase 2 compares rotations against it. This
                // replaces one of the existing cover picks, even if none of
                // the masked orders had a consistent upper bound.
                let retry = if pick == UPPERS
                    && !closed(cap)
                    && let Some(masks) = &paired
                {
                    if !s.spend(heads.len())? {
                        return Ok(None);
                    }
                    masks[best_pick].iter().any(|&b| b)
                } else {
                    false
                };
                if !retry && pick >= initial_picks && (!need_unsat_break || unsat_no_shrink >= 1) {
                    break;
                }
                if large_ontology
                    && plain_roles
                    && slots.is_empty()
                    && paired.is_none()
                    && !cap.apart()
                    && cap.split >= 2
                {
                    stalled_split = true;
                    break;
                }
                let prev_unsat = cap.open_work().0;
                // Spend the first four existing cover picks on two class orders,
                // then test the opposite property choices only at open roots.
                // Nested variants advance each pass. On pass three the endpoint
                // preference can also change class choices for witnesses.
                let mut cur_pick = if retry { best_pick } else { pick };
                let (global, root) = if let Some(masks) = &paired
                    && pick < UPPERS
                {
                    if !s.spend(heads.len().saturating_mul(4))? {
                        return Ok(None);
                    }
                    cur_pick = pick % 2;
                    let spec = split::RotSpec {
                        rot: 1 - cur_pick,
                        tax: &low_tax,
                        rows: &low_rows,
                        active: Some(&masks[cur_pick]),
                    };
                    let root = (pick >= 2).then_some(split::RootAltPick::Rot(split::RotSpec {
                        rot: cur_pick,
                        ..spec
                    }));
                    (Some(spec), root)
                } else {
                    (None, None)
                };
                let variant = if retry { best_pick } else { pick };
                let result = run_split(cur_pick, variant, None, None, global, root, cap, runs)?;
                // A second pick cannot repair a missing first upper or
                // an unknown type row on a detached plan.
                if private.is_some() && (cap.count == 0 || cap.apart() || cap.broken) {
                    cap.broken = true;
                    return Ok(None);
                }
                match result {
                    SplitRun::Stop => {
                        stalled_split = true;
                        break;
                    }
                    SplitRun::Duplicate { width, .. } => {
                        picks = width.clamp(1, UPPERS).max(orders);
                        best_width = best_width.max(width);
                        pick += 1;
                        if cache {
                            cached_picks.set(pick);
                        }
                    }
                    SplitRun::Ran {
                        width,
                        folded,
                        shrunk,
                        this_unsat,
                    } => {
                        picks = width.clamp(1, UPPERS).max(orders);
                        best_width = best_width.max(width);
                        pick += 1;
                        if cache {
                            cached_picks.set(pick);
                        }
                        // Rotation and shunning start from the bare order,
                        // even when it collapses more classes than its mask.
                        if folded && (retry || this_unsat < best_unsat) {
                            best_unsat = this_unsat;
                            best_pick = cur_pick;
                        }
                        if folded {
                            consec_unfolded = 0;
                        } else if cap.count == 0 && paired.is_none() {
                            consec_unfolded += 1;
                            if consec_unfolded >= 2 {
                                stalled_split = true;
                                break;
                            }
                        }
                        #[cfg(test)]
                        if pick == UPPERS + 1 && paired.is_some() && global.is_none() {
                            tests::BARE_ORDER.set(Some(tests::BareOrder {
                                pick: cur_pick,
                                variant,
                                folded,
                                folds: cap.split,
                                unsat: this_unsat,
                                baseline: best_unsat,
                            }));
                        }
                        if closed(cap) {
                            break;
                        }
                        let cur_unsat = cap.open_work().0;
                        if pick > initial_picks && !retry {
                            if cur_unsat < prev_unsat {
                                unsat_no_shrink = 0;
                            } else {
                                unsat_no_shrink += 1;
                            }
                        } else if cap.count > 0
                            && pick >= 2
                            && (cache || pick > cached_picks.get())
                            && (paired.is_none() || retry)
                            && folded
                            && !shrunk
                            && cur_unsat == 0
                        {
                            stalled_split = true;
                            break;
                        }
                    }
                }
            }
            // Sweep nested-union `variant` picks when there are no guarded top-level union
            // covers (when covers exist, Phase 2A/2B already sweep `vp` alongside rotation).
            if !stalled_split
                && !split::covers(&heads)
                && best_width > 1
                && cap.count > 0
                && !closed(cap)
            {
                let sweep_max = best_width.min(UPPERS);
                let mut vp_no_shrink = 0usize;
                for vp in 0..sweep_max {
                    if closed(cap) {
                        break;
                    }
                    if vp == best_pick {
                        continue;
                    }
                    match run_split(best_pick, vp, None, None, None, None, cap, runs)? {
                        SplitRun::Stop => {
                            stalled_split = true;
                            break;
                        }
                        SplitRun::Duplicate { .. } => {}
                        SplitRun::Ran {
                            folded,
                            shrunk,
                            this_unsat,
                            ..
                        } => {
                            if folded && this_unsat < best_unsat {
                                best_unsat = this_unsat;
                            }
                            if shrunk {
                                vp_no_shrink = 0;
                            } else {
                                vp_no_shrink += 1;
                                if vp_no_shrink >= 2 {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            // Phase 2: Coherent hierarchy-consistent union rotation (global safe units, then
            // root-only alternate probes for any poison units, then a bounded target-shun
            // fallback if a large residual or unsat-in-all set still remains).
            if !stalled_split && split::covers(&heads) && cap.count > 0 && !closed(cap) {
                let words = low_tax.nodes().len().div_ceil(64);
                let heavy_lower = released_lower.get().max(lower_bytes.get()) >= 256 * 1024 * 1024;
                // Limit rotation retries when a counted module must be rebuilt.
                let rotation_limit = if heavy_lower && refined_unions && !slots.is_empty() {
                    2
                } else if heavy_lower {
                    3
                } else {
                    6
                };
                let max_rot = split::max_union_group_size(&heads).clamp(2, rotation_limit);
                #[cfg(test)]
                {
                    if cache {
                        tests::BETWEEN_PICKS_STATE.set((cached_picks.get(), cap.split));
                    }
                    tests::pressure(tests::Stage::BetweenPicks, &s)?;
                }
                // After the complementary uppers, plan from a class-only
                // intersection. Leave poison isolation and root alternates
                // available whenever compatible choices fail to finish.
                let mut retry_singletons = true;
                if refined_unions
                    && large_ontology
                    && triggers.len() > 64
                    && !slots.is_empty()
                    && !cap.broken
                    && !cap.apart()
                    && cap.split >= 2
                    && cap.open_rows.unsat == 0
                {
                    match avoid_targets(
                        cap,
                        Some(&heads),
                        &low_tax,
                        &low_rows,
                        best_unsat,
                        &s,
                        |cap, mask| {
                            run_split(
                                best_pick,
                                best_pick,
                                Some(mask),
                                Some(mask),
                                None,
                                None,
                                cap,
                                runs,
                            )
                        },
                    )? {
                        Avoidance::Fallback => {}
                        Avoidance::Continue => retry_singletons = false,
                        Avoidance::Stop => return Ok(Some(())),
                    }
                }
                let (units, _units_held) = split::rotation_units(&heads, &low_tax, &low_rows, &s)?;
                // Phase 2A: Global hierarchy-consistent rotation across all non-poison union
                // units simultaneously (`rot = 0..max_rot`, paired with `variant_pick = best_pick
                // + rot` so nested unions inside existentials rotate in lockstep). If a rotation
                // triggers a global collapse (`this_unsat > collapse_thresh`), binary-bisect the
                // active units to pinpoint and quarantine the 1–3 poison units while immediately
                // folding every non-collapsing half into `cap`.
                let mut poison_unit = vec![false; units.len()];
                let build_mask = |unit_idxs: &[usize]| -> Vec<bool> {
                    let mut m = vec![false; heads.len()];
                    for &u in unit_idxs {
                        for &c in &units[u] {
                            m[c] = true;
                        }
                    }
                    m
                };
                if !units.is_empty() {
                    let mut isolate_runs = 0usize;
                    let max_isolate_runs = if heavy_lower { 6 } else { 28 };
                    let max_isolate_per_rot = if heavy_lower { 4 } else { 16 };
                    let mut rot_no_shrink = 0usize;
                    for rot in 0..max_rot {
                        if stalled_split || closed(cap) {
                            break;
                        }
                        let (mut active, _active_held) = split::changed_rotation_units(
                            &heads, &units, best_pick, rot, &low_tax, &low_rows, &s,
                        )?;
                        active.retain(|&u| !poison_unit[u]);
                        if active.is_empty() {
                            continue;
                        }
                        let collapse_thresh = collapse_threshold(best_unsat);
                        let mask = build_mask(&active);
                        let spec = split::RotSpec {
                            rot,
                            tax: &low_tax,
                            rows: &low_rows,
                            active: Some(&mask),
                        };
                        let vp = rot;
                        let res =
                            run_split(best_pick, vp, None, None, Some(spec), None, cap, runs)?;
                        match res.for_rotation(collapse_thresh) {
                            SplitRun::Stop => {
                                stalled_split = true;
                                break;
                            }
                            SplitRun::Duplicate { .. } => {}
                            SplitRun::Ran {
                                folded,
                                shrunk,
                                this_unsat,
                                ..
                            } => {
                                let collapsed = !folded || this_unsat > collapse_thresh;
                                if collapsed && active.len() > 1 && isolate_runs < max_isolate_runs
                                {
                                    let mut rot_iso = 0usize;
                                    let mut queue: std::collections::VecDeque<Vec<usize>> =
                                        std::collections::VecDeque::new();
                                    let mid = active.len() / 2;
                                    queue.push_back(active[..mid].to_vec());
                                    queue.push_back(active[mid..].to_vec());
                                    let mut bisected_shrunk = shrunk;
                                    while let Some(grp) = queue.pop_front() {
                                        if stalled_split
                                            || closed(cap)
                                            || isolate_runs >= max_isolate_runs
                                            || rot_iso >= max_isolate_per_rot
                                        {
                                            break;
                                        }
                                        let hmask = build_mask(&grp);
                                        let hspec = split::RotSpec {
                                            rot,
                                            tax: &low_tax,
                                            rows: &low_rows,
                                            active: Some(&hmask),
                                        };
                                        isolate_runs += 1;
                                        rot_iso += 1;
                                        match run_split(
                                            best_pick,
                                            vp,
                                            None,
                                            None,
                                            Some(hspec),
                                            None,
                                            cap,
                                            runs,
                                        )?
                                        .for_rotation(collapse_thresh)
                                        {
                                            SplitRun::Stop => {
                                                stalled_split = true;
                                                break;
                                            }
                                            SplitRun::Duplicate { .. } => {}
                                            SplitRun::Ran {
                                                folded: hf,
                                                shrunk: hs,
                                                this_unsat: hu,
                                                ..
                                            } => {
                                                if hs {
                                                    bisected_shrunk = true;
                                                }
                                                let hcoll = !hf || hu > collapse_thresh;
                                                if hcoll {
                                                    if grp.len() == 1 {
                                                        poison_unit[grp[0]] = true;
                                                    } else {
                                                        let hmid = grp.len() / 2;
                                                        queue.push_back(grp[..hmid].to_vec());
                                                        queue.push_back(grp[hmid..].to_vec());
                                                    }
                                                } else if hf && hu < best_unsat {
                                                    best_unsat = hu;
                                                }
                                            }
                                        }
                                    }
                                    if bisected_shrunk {
                                        rot_no_shrink = 0;
                                    }
                                } else if collapsed && active.len() == 1 {
                                    poison_unit[active[0]] = true;
                                } else {
                                    if folded && this_unsat < best_unsat {
                                        best_unsat = this_unsat;
                                    }
                                    if shrunk {
                                        rot_no_shrink = 0;
                                    } else {
                                        rot_no_shrink += 1;
                                        let ow = cap.open_work();
                                        if (ow.1 == 0
                                            && ow.2 == 0
                                            && ow.3 == 0
                                            && rot_no_shrink >= 1)
                                            || (rot >= 2
                                                && ((ow.0 == 0
                                                    && (rot_no_shrink >= 2 || ow.2 <= 100))
                                                    || (rot_no_shrink >= 2 && ow.2 <= 100)))
                                        {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                // Keep single-target avoidance when the compatible schedule
                // was unavailable or a grouped pick failed.
                if retry_singletons && refined_unions && !stalled_split && !closed(cap) {
                    stalled_split = matches!(
                        avoid_targets(
                            cap,
                            None,
                            &low_tax,
                            &low_rows,
                            best_unsat,
                            &s,
                            |cap, mask| run_split(
                                best_pick,
                                best_pick,
                                Some(mask),
                                Some(mask),
                                None,
                                None,
                                cap,
                                runs
                            )
                        )?,
                        Avoidance::Stop
                    );
                }
                // Phase 2B: Root-only hierarchy-consistent cyclic rotation. Existential fillers
                // and individuals keep the safe `best_pick` default, while open-class probes
                // rotate coherently through quarantined poison units (such as `UBERON_0001062`
                // and `RO_0002207`) with zero filler collapse.
                if !stalled_split && !closed(cap) && cap.open_work().1 > 0 {
                    let poison_idxs: Vec<usize> =
                        (0..units.len()).filter(|&u| poison_unit[u]).collect();
                    let poison_mask = (!poison_idxs.is_empty()).then(|| build_mask(&poison_idxs));
                    let root_max_rot = if poison_mask.is_some() {
                        let p_max = poison_idxs
                            .iter()
                            .flat_map(|&u| units[u].iter())
                            .map(|&c| heads[c].group_size())
                            .max()
                            .unwrap_or(2);
                        p_max.clamp(2, max_rot)
                    } else {
                        max_rot
                    };
                    let mut root_no_shrink = 0usize;
                    for rot in 0..root_max_rot {
                        if closed(cap) || cap.open_work().1 == 0 {
                            break;
                        }
                        let spec = split::RotSpec {
                            rot,
                            tax: &low_tax,
                            rows: &low_rows,
                            active: poison_mask.as_deref(),
                        };
                        let vp = rot;
                        match run_split(
                            best_pick,
                            vp,
                            None,
                            None,
                            None,
                            Some(split::RootAltPick::Rot(spec)),
                            cap,
                            runs,
                        )? {
                            SplitRun::Stop => {
                                stalled_split = true;
                                break;
                            }
                            SplitRun::Duplicate { .. } => {}
                            SplitRun::Ran { shrunk, .. } => {
                                if shrunk {
                                    root_no_shrink = 0;
                                } else {
                                    root_no_shrink += 1;
                                    if rot >= 1 && root_no_shrink >= 2 {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                // Phase 2B.5: Target-shunned nested-union pass (`variant_shun`). When nested
                // unions inside existentials (e.g. `∃has_part.(Complete ⊔ Partial)`) appear
                // with inverted disjunct orders across subclasses, uniform `vp = 0/1` leaves
                // one branch open; shunning open targets in `Rewrite::expr` resolves all of
                // them consistently in one Horn run.
                if !stalled_split && best_width > 1 && !closed(cap) && cap.open_work().2 > 0 {
                    let Some(open_targets) = cap.extra(&low_tax, &low_rows, &s)? else {
                        return Ok(None);
                    };
                    let ot_bytes = vec_bytes(&open_targets);
                    if !open_targets.is_empty() {
                        s.grow(words * size_of::<u64>())?;
                        let mut vshun = vec![0u64; words];
                        for &l in &open_targets {
                            vshun[l as usize / 64] |= 1 << (l as usize % 64);
                        }
                        drop(open_targets);
                        meter.free(ot_bytes);
                        let safe_idxs: Vec<usize> =
                            (0..units.len()).filter(|&u| !poison_unit[u]).collect();
                        let safe_mask = (!safe_idxs.is_empty()).then(|| build_mask(&safe_idxs));
                        let safe_spec = safe_mask.as_deref().map(|m| split::RotSpec {
                            rot: 1,
                            tax: &low_tax,
                            rows: &low_rows,
                            active: Some(m),
                        });
                        if matches!(
                            run_split(
                                best_pick,
                                best_pick,
                                None,
                                Some(&vshun),
                                safe_spec,
                                None,
                                cap,
                                runs,
                            )?,
                            SplitRun::Stop
                        ) {
                            stalled_split = true;
                        }
                        meter.free(words * size_of::<u64>());
                    } else {
                        drop(open_targets);
                        meter.free(ot_bytes);
                    }
                }
                // Phase 2C: Targeted global shunning fallback ONLY when unsat-in-all classes
                // or a large open-obligation residual (> 256) remain after coherent rotation.
                let rem_work = cap.open_work();
                if !stalled_split && !closed(cap) && (rem_work.0 > 0 || rem_work.2 > 256) {
                    let disj_nodes =
                        split::union_disjunct_nodes(&heads, &low_tax, low_rows.bottom as usize);
                    let next_shun_targets =
                        |cap: &Cap, poison: &FxHashSet<u32>| -> Result<Option<Vec<u32>>, Error> {
                            let Some(mut all) = cap.extra_by_freq(&low_tax, &low_rows, &s)? else {
                                return Ok(None);
                            };
                            all.retain(|l| !poison.contains(l));
                            let has_direct = all.iter().any(|l| disj_nodes.contains(l));
                            if has_direct {
                                all.retain(|l| disj_nodes.contains(l));
                            } else {
                                let diff = split::differentiating_shun_nodes(
                                    &heads, &low_tax, &low_rows, &all,
                                );
                                if !diff.is_empty() {
                                    all.retain(|l| diff.contains(l));
                                }
                            }
                            Ok(Some(all))
                        };
                    let mut shun_queue: std::collections::VecDeque<Vec<u32>> =
                        std::collections::VecDeque::new();
                    let mut poison: FxHashSet<u32> = FxHashSet::default();
                    let Some(init_extra) = next_shun_targets(cap, &poison)? else {
                        return Ok(None);
                    };
                    if !init_extra.is_empty() {
                        shun_queue.push_back(init_extra);
                    } else {
                        meter.free(vec_bytes(&init_extra));
                    }
                    let mut shun_runs = 0usize;
                    let mut no_shrink_runs = 0usize;
                    if large_ontology
                        && plain_roles
                        && slots.is_empty()
                        && paired.is_none()
                        && !cap.apart()
                        && cap.split >= 2
                    {
                        for b in shun_queue.drain(..) {
                            meter.free(vec_bytes(&b));
                        }
                    }
                    while let Some(mut batch) = shun_queue.pop_front() {
                        const MAX_SHUN_RUNS: usize = 12;
                        let max_shun = if large_ontology
                            && plain_roles
                            && slots.is_empty()
                            && !cap.apart()
                            && cap.open_work().0 == 0
                        {
                            2
                        } else if heavy_lower {
                            3
                        } else {
                            MAX_SHUN_RUNS
                        };
                        if closed(cap) || shun_runs >= max_shun {
                            meter.free(vec_bytes(&batch));
                            break;
                        }
                        let Some(live_extra) = cap.extra(&low_tax, &low_rows, &s)? else {
                            meter.free(vec_bytes(&batch));
                            for b in shun_queue.drain(..) {
                                meter.free(vec_bytes(&b));
                            }
                            return Ok(None);
                        };
                        batch
                            .retain(|l| !poison.contains(l) && live_extra.binary_search(l).is_ok());
                        meter.free(vec_bytes(&live_extra));
                        if batch.is_empty() {
                            meter.free(vec_bytes(&batch));
                            continue;
                        }
                        s.grow(words * size_of::<u64>())?;
                        let mut shun = vec![0u64; words];
                        for &l in &batch {
                            shun[l as usize / 64] |= 1 << (l as usize % 64);
                        }
                        shun_runs += 1;
                        let added = run_split(
                            best_pick,
                            best_pick,
                            Some(&shun),
                            None,
                            None,
                            None,
                            cap,
                            runs,
                        )?;
                        meter.free(words * size_of::<u64>());
                        match added {
                            SplitRun::Stop => {
                                meter.free(vec_bytes(&batch));
                                stalled_split = true;
                                break;
                            }
                            SplitRun::Duplicate { .. } => {
                                if batch.len() > 1 {
                                    let mid = batch.len() / 2;
                                    let mut right = Vec::new();
                                    for &x in &batch[mid..] {
                                        s.push(&mut right, x)?;
                                    }
                                    batch.truncate(mid);
                                    shun_queue.push_front(right);
                                    shun_queue.push_back(batch);
                                } else {
                                    meter.free(vec_bytes(&batch));
                                    no_shrink_runs += 1;
                                    if no_shrink_runs >= 2 && cap.open_work().0 == 0 {
                                        break;
                                    }
                                }
                            }
                            SplitRun::Ran {
                                folded,
                                shrunk,
                                this_unsat,
                                ..
                            } => {
                                let collapsed =
                                    !folded || this_unsat > best_unsat.saturating_add(128);
                                if collapsed && batch.len() > 1 {
                                    let mid = batch.len() / 2;
                                    let mut right = Vec::new();
                                    for &x in &batch[mid..] {
                                        s.push(&mut right, x)?;
                                    }
                                    batch.truncate(mid);
                                    shun_queue.push_front(right);
                                    shun_queue.push_back(batch);
                                    if shrunk {
                                        no_shrink_runs = 0;
                                    }
                                } else {
                                    if collapsed && batch.len() == 1 {
                                        poison.insert(batch[0]);
                                    }
                                    meter.free(vec_bytes(&batch));
                                    if shrunk {
                                        no_shrink_runs = 0;
                                        if folded && this_unsat < best_unsat {
                                            best_unsat = this_unsat;
                                        }
                                        if shun_queue.is_empty() && !closed(cap) {
                                            let Some(next_extra) = next_shun_targets(cap, &poison)?
                                            else {
                                                return Ok(None);
                                            };
                                            if !next_extra.is_empty() {
                                                shun_queue.push_back(next_extra);
                                            } else {
                                                meter.free(vec_bytes(&next_extra));
                                            }
                                        }
                                    } else if !collapsed {
                                        no_shrink_runs += 1;
                                        if no_shrink_runs >= 3 && cap.open_work().0 == 0 {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    for b in shun_queue.drain(..) {
                        meter.free(vec_bytes(&b));
                    }
                }
                // Phase 2D: If any differentiating open target still remains (e.g. from a
                // union group of size > 6), do one targeted RootAlt shun run.
                if !stalled_split && !closed(cap) && cap.open_work().1 > 0 {
                    let Some(rem) = cap.extra_by_freq(&low_tax, &low_rows, &s)? else {
                        return Ok(None);
                    };
                    let rem_bytes = vec_bytes(&rem);
                    let rem_diff =
                        split::differentiating_shun_nodes(&heads, &low_tax, &low_rows, &rem);
                    drop(rem);
                    meter.free(rem_bytes);
                    if !rem_diff.is_empty() {
                        s.grow(words * size_of::<u64>())?;
                        let mut rshun = vec![0u64; words];
                        for &l in &rem_diff {
                            rshun[l as usize / 64] |= 1 << (l as usize % 64);
                        }
                        let _ = run_split(
                            best_pick,
                            best_pick,
                            None,
                            None,
                            None,
                            Some(split::RootAltPick::Shun(&low_tax, &low_rows, &rshun)),
                            cap,
                            runs,
                        )?;
                        meter.free(words * size_of::<u64>());
                    }
                }
            }
            // Remaining unshunned picks only when unsat-in-all classes remain and earlier
            // cover picks have not already plateaued on `unsat`.
            let mut extra_no_shrink = 0usize;
            while !stalled_split
                && unsat_no_shrink == 0
                && pick < picks
                && !closed(cap)
                && (cap.count == 0 || cap.open_work().0 > 0)
            {
                if slots.is_empty() && cap.count == 0 && pick >= 2 {
                    break;
                }
                match run_split(pick, pick, None, None, None, None, cap, runs)? {
                    SplitRun::Stop => break,
                    SplitRun::Duplicate { width, .. } => {
                        picks = width.clamp(1, UPPERS).max(orders);
                        pick += 1;
                    }
                    SplitRun::Ran { width, shrunk, .. } => {
                        picks = width.clamp(1, UPPERS).max(orders);
                        pick += 1;
                        if cap.count > 0 && !shrunk {
                            extra_no_shrink += 1;
                            let has_unsat = cap.open_work().0 > 0;
                            if !has_unsat || extra_no_shrink >= 3 {
                                break;
                            }
                        } else if shrunk {
                            extra_no_shrink = 0;
                        }
                    }
                }
            }
            drop(run_split);
            drop(pre_base_loc);
            drop(local_base);
            drop(pre_base_marked);
            drop(seen_split);
            Ok(Some(()))
        };
        // Leave the round's scope to release recipes, marked axioms and
        // their borrowing locality index before retrying without caches.
        // Keep every completed fold and the work already spent.
        for cache in [true, false] {
            let mark = meter.mark();
            let cap_before = cap.bytes;
            let result = round(cap, runs, cache);
            cap.settle_meter(mark, cap_before, &meter);
            match result {
                Err(Error::Memory { .. }) if cache && retry_uncached.get() => continue,
                Ok(_) | Err(Error::Memory { .. }) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    };
    // whether the guarded round in hand may stop early for the batched settlement, and
    // where it did: the kind of the round and the state of its picks, from which the
    // round goes on when the settlement gives no answer
    let early = Cell::new(false);
    let handed: Cell<Option<Handed>> = Cell::new(None);
    let resume: Cell<Option<Handed>> = Cell::new(None);
    // Guarded bounds, when no pick is consistent for every element or the picks leave
    // the types of an individual apart. The first keep every existential restriction,
    // so that the classes keep what the restrictions prove of them, and the next guard
    // the restrictions, so that an individual with a known successor makes no other. The
    // last also gives each profile picks of its own.
    // One round of guarded bounds, which says whether it added a bound.
    // `elect_mode`: 0 = none, 1 = functional/counted properties only, 2 = all Horn existentials.
    let guard =
        |elect_mode: u8, assign: bool, cap: &mut Cap, runs: &mut usize| -> Result<bool, Error> {
            let guard_restrictions = elect_mode > 0;
            let before = cap.count;
            let mark = meter.mark();
            let cap_before = cap.bytes;
            let round = |cap: &mut Cap, runs: &mut usize| -> Result<Option<()>, Error> {
                let deep = if assign {
                    guarded::Deep::Nested
                } else {
                    guarded::Deep::Unions
                };
                let Some(mut clauses) = guarded::clauses(&triggers, deep, &s)? else {
                    return Ok(None);
                };
                // a bound that assigns its picks also guards the restrictions of the Horn
                // clauses that the axioms that are not Horn were read as
                let split = if assign && guard_restrictions {
                    std::mem::take(&mut clauses.horn)
                } else {
                    Vec::new()
                };
                let low_hierarchy = if guard_restrictions {
                    Rows::from_taxonomy(&low_tax, &meter, limits)?
                } else {
                    Rows::default()
                };
                let mut plain: Vec<&K> = Vec::new();
                if guard_restrictions {
                    let func_props = if elect_mode == 1 {
                        let Some(fp) = guarded::functional_existential_props(
                            base.iter()
                                .copied()
                                .chain(lower.iter())
                                .chain(triggers.iter().copied()),
                            &s,
                        )?
                        else {
                            return Ok(None);
                        };
                        Some(fp)
                    } else {
                        None
                    };
                    let elected = guarded::elect(
                        base.iter().copied().chain(lower.iter()).chain(split.iter()),
                        &mut clauses,
                        &mut plain,
                        assign,
                        func_props.as_ref().map(|(set, _)| set),
                        &s,
                    )?;
                    if elected.is_none() {
                        return Ok(None);
                    }
                    for ax in &low_hierarchy.axioms {
                        s.push(&mut plain, ax)?;
                    }
                } else {
                    for ax in base.iter().copied().chain(lower.iter()) {
                        s.push(&mut plain, ax)?;
                    }
                }
                let mut spec_horn: Vec<K> = Vec::new();
                let mut spec_witness: Vec<K> = Vec::new();
                if guard_restrictions && assign {
                    if let Some((eh, ew)) = guarded::specialize_existentials(
                        &plain,
                        &triggers,
                        &mut clauses,
                        &low_tax,
                        &low_rows,
                        &individuals,
                        &low_types,
                        &s,
                    )? {
                        spec_horn = eh;
                        spec_witness = ew;
                    }
                    for ax in &spec_horn {
                        s.push(&mut plain, ax)?;
                    }
                }
                let min_specs = if guard_restrictions && assign {
                    let Some(specs) = guarded::min_card_specs(
                        &plain,
                        &clauses,
                        &triggers,
                        &low_tax,
                        &low_rows,
                        &individuals,
                        &low_types,
                        &s,
                    )?
                    else {
                        return Ok(None);
                    };
                    specs
                } else {
                    Vec::new()
                };
                let Some(mut witness) = guarded::witnesses(&mut clauses, &s)? else {
                    return Ok(None);
                };
                if !guarded::min_card_witnesses(&min_specs, &clauses, &mut witness, &s)? {
                    return Ok(None);
                }
                for ax in spec_witness {
                    s.push(&mut witness, ax)?;
                }
                // the classes of the restrictions that make an element, which only the
                // witness run holds
                let mut sites = None;
                let mut beside: Vec<K> = Vec::new();
                if assign
                    && let Some((found, axioms)) = guarded::sites(
                        plain.iter().copied().chain(clauses.horn.iter()),
                        &clauses,
                        &s,
                    )?
                {
                    sites = Some(found);
                    beside = axioms;
                }
                // the witness run: the lower bound with the witness axioms, less the
                // restrictions that the bound guards
                let ran = if beside.is_empty() {
                    run_on(&plain, &clauses.horn, &witness, true, runs)?
                } else {
                    s.grow((plain.len() + beside.len()) * size_of::<&K>())?;
                    let with: Vec<&K> = plain.iter().copied().chain(beside.iter()).collect();
                    run_on(&with, &clauses.horn, &witness, true, runs)?
                };
                let Some((plus, true, plus_tax, _, _)) = ran else {
                    return Ok(None);
                };
                s.grow(plus_tax.estimated_bytes())?;
                let Some(plus_types) = types(&plus.sat, &plus_tax, &individuals, false, &s)? else {
                    return Ok(None);
                };
                drop(plus);
                let Some(plus_rows) = closure(&plus_tax, false, &s)? else {
                    return Ok(None);
                };
                let mut refute = Vec::new();
                let mut refute_ind = Vec::new();
                let mut asserted = Vec::new();
                let mut valued = Vec::new();
                if assign {
                    let Some(found) =
                        guarded::asserted(plain.iter().copied(), &nameless, &plus_tax, &s)?
                    else {
                        return Ok(None);
                    };
                    asserted = found;
                    if let Some(sites) = &sites {
                        let Some(found) = sites.valued(&individuals, &plus_tax, &s)? else {
                            return Ok(None);
                        };
                        valued = found;
                    }
                    let Some((found_n, found_i)) = guarded::refutations(
                        &plain,
                        &beside,
                        &triggers,
                        &plus_tax,
                        &plus_rows,
                        &individuals,
                        &plus_types,
                        &mut clauses,
                        &s,
                    )?
                    else {
                        return Ok(None);
                    };
                    refute = found_n;
                    refute_ind = found_i;
                }
                let allow_direct = (plus_tax.nodes().len() > 2048
                    || (individuals.is_empty() && nameless.is_empty()))
                    && (assign || nameless.is_empty());
                let Some(profiles) = guarded::profiles(
                    &plain,
                    &triggers,
                    &plus_tax,
                    &plus_rows,
                    &plus_types,
                    individuals.len(),
                    allow_direct,
                    &clauses,
                    &refute,
                    &refute_ind,
                    &asserted,
                    &valued,
                    &s,
                )?
                else {
                    return Ok(None);
                };
                let bottom = plus_rows.bottom as usize;
                // only the picks that a bound assigns read the rows and types again
                let plus_rows = assign.then_some(plus_rows);
                let plus_types = if assign { plus_types } else { Vec::new() };
                drop((refute, refute_ind, asserted, valued));
                let Some(fixed) = guarded::fixed(
                    &plain,
                    &witness,
                    &clauses,
                    &profiles,
                    &plus_tax,
                    bottom,
                    &individuals,
                    &nameless,
                    sites.as_ref(),
                    &min_specs,
                    assign,
                    &s,
                )?
                else {
                    return Ok(None);
                };
                enum BoundRun {
                    Folded { shrunk: bool },
                    Rejected,
                    Duplicate,
                    Memory,
                    Stop,
                }
                let direct_low: Vec<bool> = if profiles.direct.iter().any(|&d| d) {
                    s.grow(low_tax.nodes().len())?;
                    let mut flags = vec![false; low_tax.nodes().len()];
                    for (x, &is_dir) in profiles.direct.iter().enumerate() {
                        if !is_dir {
                            continue;
                        }
                        for c in &plus_tax.node(x).classes {
                            if !s.spend_with_poll_interval(1, 32)? {
                                return Ok(None);
                            }
                            if let Some(l) = low_tax.node_of(c) {
                                flags[l] = true;
                            }
                        }
                    }
                    flags
                } else {
                    Vec::new()
                };
                let direct_low_ref = (!direct_low.is_empty()).then_some(direct_low.as_slice());
                let mut seen_guard = SeenUppers::new(&meter);
                // One bound from the axioms of a pick, memoized against prior normalized picks
                // in this round and stopping immediately on memory refusal.
                let mut bound = |pick: guarded::Pick,
                                 pick_idx: usize,
                                 cap: &mut Cap,
                                 runs: &mut usize|
                 -> Result<BoundRun, Error> {
                    let guarded::Pick {
                        axioms: mut owned,
                        placed,
                    } = pick;
                    if !min_specs.is_empty()
                        && !guarded::min_card_pick_axioms(&min_specs, pick_idx, &mut owned, &s)?
                    {
                        meter.free(heap(&owned) + vec_bytes(&owned));
                        return Ok(BoundRun::Stop);
                    }
                    let owned_before_heap = heap(&owned);
                    let owned_before_vec = vec_bytes(&owned);
                    // The axioms that place the profiles are distinct and in the order of
                    // their right sides and profiles already, so only the rest is sorted.
                    sort(&mut owned[placed..], limits)?;
                    owned.dedup();
                    let owned_after_heap = heap(&owned);
                    meter.free(owned_before_heap.saturating_sub(owned_after_heap));
                    if !seen_guard.insert_if_new(&owned, &s)? {
                        meter.free(owned_after_heap + owned_before_vec);
                        drop(owned);
                        return Ok(BoundRun::Duplicate);
                    }
                    let outcome =
                        run_on_sat_outcome(&fixed.kept, &[], &fixed.owned, &owned, 0, runs)?;
                    meter.free(owned_after_heap + owned_before_vec);
                    drop(owned);
                    let up = match outcome {
                        RunSatOutcome::Done(up, true) => up,
                        RunSatOutcome::Done(_, false) | RunSatOutcome::Declined => {
                            return Ok(BoundRun::Rejected);
                        }
                        RunSatOutcome::Memory => return Ok(BoundRun::Memory),
                    };
                    // the bound proves the ontology consistent from a model with an element
                    // that takes every pick, which an ontology without an individual needs
                    if up
                        .sat
                        .met_class_ex(&guarded::probe(crate::vocab::OWL_THING))
                        .is_some_and(|e| up.sat.is_bottom(e))
                    {
                        up.retire(limits);
                        return Ok(BoundRun::Rejected);
                    }
                    let before_count = cap.count;
                    let before_work = cap.open_work();
                    let folded = cap.fold_sat(
                        &up.sat,
                        &low_tax,
                        &low_rows,
                        &individuals,
                        &low_types,
                        true,
                        false,
                        false,
                        direct_low_ref,
                        &s,
                    )?;
                    up.retire(limits);
                    if folded.is_none() {
                        return Ok(BoundRun::Stop);
                    }
                    cap.guarded += 1;
                    let after_work = cap.open_work();
                    let shrunk = before_count == 0
                        || after_work.0 < before_work.0
                        || after_work.1 < before_work.1
                        || after_work.2 < before_work.2
                        || after_work.3 < before_work.3;
                    Ok(BoundRun::Folded { shrunk })
                };
                // A round that stopped early for the batched settlement goes on from the
                // picks it made. What precedes them reads no bound, so it is the same.
                let resumed = resume
                    .take()
                    .filter(|h| h.elect_mode == elect_mode && h.assign == assign);
                let mut picks = resumed.as_ref().map_or(1, |h| h.picks);
                let mut pick = resumed.as_ref().map_or(0, |h| h.pick);
                let mut base_pick: Option<usize> = resumed.as_ref().and_then(|h| h.base_pick);
                let mut guard_mem_over = false;
                let mut consec_rejected = resumed.as_ref().map_or(0, |h| h.consec_rejected);
                // whether the picks end for a reason other than the settlement
                let mut picks_done = true;
                if resumed.is_some_and(|h| h.picks_done) {
                    // the picks had ended, and the round goes on after them
                    pick = picks;
                }
                while pick < picks {
                    // On negative-universal-heavy ontologies (`A ≡ ∀r.B`), pick 1 enables
                    // `follow = true` and selects the coalesced `∃r.¬B` witness branch
                    // instead of forcing `⊤ ⊑ A` globally (pick 0), avoiding catastrophic
                    // Horn conclusion blowup before pick 1 closes the bounds.
                    let actual_pick =
                        if medium_plain && !prefer_profiles && guard_restrictions && assign {
                            [0, 2, 1, 3].get(pick).copied().unwrap_or(pick)
                        } else if prefer_profiles && assign {
                            // Follow earlier choices to avoid disjoint picks for the same endpoint.
                            [1, 3, 0, 2].get(pick).copied().unwrap_or(pick)
                        } else if neg_univ_heavy && assign {
                            match pick {
                                0 => 1,
                                1 => 0,
                                other => other,
                            }
                        } else {
                            pick
                        };
                    let made = if let Some(plus_rows) = &plus_rows {
                        guarded::assigned(
                            &plain,
                            &triggers,
                            &clauses,
                            &profiles,
                            &plus_tax,
                            plus_rows,
                            &individuals,
                            &plus_types,
                            sites.as_ref(),
                            actual_pick,
                            None,
                            None,
                            &s,
                        )?
                    } else {
                        guarded::picked(
                            &triggers,
                            &clauses,
                            &profiles,
                            &plus_tax,
                            bottom,
                            &individuals,
                            actual_pick,
                            &s,
                        )?
                        .map(|(axioms, width)| (guarded::Pick { axioms, placed: 0 }, width))
                    };
                    let Some((owned, width)) = made else {
                        break;
                    };
                    let limit = if guard_restrictions && assign && cap.count == 0 {
                        GUARDED * 4
                    } else {
                        GUARDED
                    };
                    picks = width.clamp(1, limit);
                    if guard_restrictions && assign && cap.count == 0 && picks < limit {
                        picks = limit;
                    }
                    let cur_pick = actual_pick;
                    pick += 1;
                    match bound(owned, cur_pick, cap, runs)? {
                        BoundRun::Stop => return Ok(None),
                        BoundRun::Memory => {
                            guard_mem_over = true;
                            break;
                        }
                        BoundRun::Folded { shrunk } => {
                            consec_rejected = 0;
                            base_pick.get_or_insert(cur_pick);
                            let small_residual = large_ontology && {
                                let w = cap.open_work();
                                small_guard_remainder(medium_plain && !cap.apart(), w)
                            };
                            if (medium_plain && assign && !prefer_profiles && cap.count >= 2)
                                || pick >= GUARDED
                                || (!cap.apart() && !cap.has_open())
                                || (cap.count > 1 && !shrunk)
                                || small_residual
                            {
                                break;
                            }
                            if early.get()
                                && (cap.apart() || (prefer_profiles && assign))
                                && settles(cap)
                            {
                                picks_done = false;
                                break;
                            }
                        }
                        BoundRun::Rejected => {
                            consec_rejected += 1;
                            if large_ontology && cap.count == 0 && !assign && consec_rejected >= 2 {
                                break;
                            }
                        }
                        BoundRun::Duplicate => {}
                    }
                }
                if guard_mem_over {
                    drop(seen_guard);
                    return Ok(Some(()));
                }
                // The batched settlement decides the types and rows that the first
                // bounds of a large ontology leave. Each further bound costs a Horn run
                // over every profile's guards and often closes little, so the round stops
                // here. It goes on from its picks when the settlement gives no answer.
                if early.get() && (cap.apart() || (prefer_profiles && assign)) && settles(cap) {
                    handed.set(Some(Handed {
                        elect_mode,
                        assign,
                        pick,
                        picks,
                        base_pick,
                        consec_rejected,
                        picks_done,
                    }));
                    drop(seen_guard);
                    return Ok(Some(()));
                }
                // Bounds whose picks avoid the classes that the bounds in hand still add to
                // a row or to the types of an individual. A pick that is below such a class
                // gives the class to every element that takes it, and another disjunct of
                // the same right side may not.
                let Some(plus_rows) = &plus_rows else {
                    drop(seen_guard);
                    return Ok(Some(()));
                };
                let words = plus_tax.nodes().len().div_ceil(64);
                let make_shun = |nodes: &[u32]| -> Result<Vec<u64>, Error> {
                    s.grow(words * size_of::<u64>())?;
                    let mut shun = vec![0u64; words];
                    for &l in nodes {
                        if let Some(class) = low_tax.node(l as usize).classes.first()
                            && let Some(n) = plus_tax.node_of(class)
                        {
                            shun[n / 64] |= 1 << (n % 64);
                        }
                    }
                    Ok(shun)
                };
                // Helper: profiles of individuals that currently have an apart type in `cap`,
                // or profiles of nodes in `open`.
                let apart_ind_profiles = |cap: &Cap| -> Result<Vec<bool>, Error> {
                    s.grow(profiles.count())?;
                    let mut mask = vec![false; profiles.count()];
                    if let Some(et) = &cap.extra_types {
                        for &p in et {
                            let ind = (p >> 32) as usize;
                            if ind < individuals.len() {
                                mask[profiles.of_individual(ind) as usize] = true;
                            }
                        }
                    }
                    Ok(mask)
                };
                let open_class_profiles = |open: &[u32]| -> Result<Vec<bool>, Error> {
                    s.grow(profiles.count())?;
                    let mut mask = vec![false; profiles.count()];
                    for &x in open {
                        if let Some(class) = low_tax.node(x as usize).classes.first()
                            && let Some(n) = plus_tax.node_of(class)
                        {
                            mask[profiles.of_node(n) as usize] = true;
                        }
                    }
                    Ok(mask)
                };
                // When individuals are apart, first target only the classes added to
                // individuals, scoped to the profiles of the apart individuals (then globally,
                // then one class at a time) so unrelated open classes do not force conflicts.
                if cap.count > 0 && cap.apart() {
                    let Some(mut ind_extra) = cap.ind_extra(&s)? else {
                        return Ok(None);
                    };
                    if !ind_extra.is_empty() {
                        let bp = base_pick.unwrap_or(0);
                        let shun = make_shun(&ind_extra)?;
                        let mut still_apart = true;
                        let ind_mask = apart_ind_profiles(cap)?;
                        if !(medium_plain && !prefer_profiles && cap.count >= 2)
                            && ind_mask.iter().any(|&b| b)
                            && let Some((owned, _)) = guarded::assigned(
                                &plain,
                                &triggers,
                                &clauses,
                                &profiles,
                                &plus_tax,
                                plus_rows,
                                &individuals,
                                &plus_types,
                                sites.as_ref(),
                                bp,
                                Some(&shun),
                                Some(&ind_mask),
                                &s,
                            )?
                        {
                            match bound(owned, bp, cap, runs)? {
                                BoundRun::Stop => return Ok(None),
                                BoundRun::Memory => {
                                    guard_mem_over = true;
                                }
                                BoundRun::Folded { .. } => {
                                    meter.free(vec_bytes(&ind_extra));
                                    let Some(next_extra) = cap.ind_extra(&s)? else {
                                        return Ok(None);
                                    };
                                    ind_extra = next_extra;
                                    still_apart = cap.apart();
                                }
                                BoundRun::Rejected | BoundRun::Duplicate => {}
                            }
                        }
                        let all_ok = if guard_mem_over || !still_apart {
                            true
                        } else if let Some((owned, _)) = guarded::assigned(
                            &plain,
                            &triggers,
                            &clauses,
                            &profiles,
                            &plus_tax,
                            plus_rows,
                            &individuals,
                            &plus_types,
                            sites.as_ref(),
                            bp,
                            Some(&shun),
                            None,
                            &s,
                        )? {
                            match bound(owned, bp, cap, runs)? {
                                BoundRun::Stop => return Ok(None),
                                BoundRun::Memory => {
                                    guard_mem_over = true;
                                    true
                                }
                                BoundRun::Folded { .. } => true,
                                BoundRun::Rejected | BoundRun::Duplicate => false,
                            }
                        } else {
                            false
                        };
                        meter.free(words * size_of::<u64>());
                        drop(shun);
                        if !guard_mem_over && still_apart && !all_ok {
                            let mut tried_ind: Vec<u32> = Vec::new();
                            let mut ind_no_shrink = 0usize;
                            for _ in 0..8 {
                                let Some(&l) = ind_extra.iter().find(|&&l| !tried_ind.contains(&l))
                                else {
                                    break;
                                };
                                tried_ind.push(l);
                                let shun = make_shun(&[l])?;
                                let ind_mask = apart_ind_profiles(cap)?;
                                let mask_ref =
                                    ind_mask.iter().any(|&b| b).then_some(ind_mask.as_slice());
                                let made = guarded::assigned(
                                    &plain,
                                    &triggers,
                                    &clauses,
                                    &profiles,
                                    &plus_tax,
                                    plus_rows,
                                    &individuals,
                                    &plus_types,
                                    sites.as_ref(),
                                    bp,
                                    Some(&shun),
                                    mask_ref,
                                    &s,
                                )?;
                                meter.free(words * size_of::<u64>());
                                drop(shun);
                                let Some((owned, _)) = made else {
                                    continue;
                                };
                                match bound(owned, bp, cap, runs)? {
                                    BoundRun::Stop => return Ok(None),
                                    BoundRun::Memory => {
                                        guard_mem_over = true;
                                        break;
                                    }
                                    BoundRun::Folded { shrunk } => {
                                        if shrunk {
                                            ind_no_shrink = 0;
                                        } else {
                                            ind_no_shrink += 1;
                                        }
                                        meter.free(vec_bytes(&ind_extra));
                                        let Some(next_extra) = cap.ind_extra(&s)? else {
                                            return Ok(None);
                                        };
                                        ind_extra = next_extra;
                                        if !cap.apart() || ind_no_shrink >= 2 {
                                            break;
                                        }
                                    }
                                    BoundRun::Rejected => {
                                        ind_no_shrink += 1;
                                        if ind_no_shrink >= 3 {
                                            break;
                                        }
                                    }
                                    BoundRun::Duplicate => {}
                                }
                            }
                        }
                    }
                    meter.free(vec_bytes(&ind_extra));
                }
                let mut scoped_open_tried = false;
                let mut single_tried = false;
                let mut no_shrink_turns = 0usize;
                for turn in 0..AVOIDING {
                    if guard_mem_over || cap.count == 0 {
                        break;
                    }
                    if !cap.apart() && !cap.has_open() {
                        break;
                    }
                    if large_ontology && !cap.apart() {
                        let w = cap.open_work();
                        if small_guard_remainder(medium_plain && !cap.apart(), w) {
                            break;
                        }
                    }
                    let Some(extra) = cap.extra(&low_tax, &low_rows, &s)? else {
                        return Ok(None);
                    };
                    if extra.is_empty() {
                        meter.free(vec_bytes(&extra));
                        break;
                    }
                    let shun = make_shun(&extra)?;
                    // First try shunning `extra` scoped only to the profiles of `open` classes
                    // from a known-consistent base pick (and its opposite `follow` parity), so
                    // unrelated classes and individuals never conflict with the shunned picks.
                    if !scoped_open_tried && cap.has_open() {
                        scoped_open_tried = true;
                        let open = cap.open(&low_tax, &low_rows, &s)?;
                        let open_mask = open_class_profiles(&open)?;
                        meter.free(vec_bytes(&open));
                        drop(open);
                        if open_mask.iter().any(|&b| b) {
                            let bp = base_pick.unwrap_or(0);
                            let mut ran_any = false;
                            let mut any_shrunk = false;
                            for offset in 0..2 {
                                if let Some((owned, _)) = guarded::assigned(
                                    &plain,
                                    &triggers,
                                    &clauses,
                                    &profiles,
                                    &plus_tax,
                                    plus_rows,
                                    &individuals,
                                    &plus_types,
                                    sites.as_ref(),
                                    bp + offset,
                                    Some(&shun),
                                    Some(&open_mask),
                                    &s,
                                )? {
                                    ran_any = true;
                                    match bound(owned, bp + offset, cap, runs)? {
                                        BoundRun::Stop => return Ok(None),
                                        BoundRun::Memory => {
                                            guard_mem_over = true;
                                            break;
                                        }
                                        BoundRun::Folded { shrunk } => any_shrunk |= shrunk,
                                        BoundRun::Rejected | BoundRun::Duplicate => {}
                                    }
                                }
                            }
                            if ran_any {
                                meter.free(words * size_of::<u64>());
                                drop(shun);
                                meter.free(vec_bytes(&extra));
                                drop(extra);
                                if !any_shrunk {
                                    no_shrink_turns += 1;
                                    if no_shrink_turns >= 2 {
                                        break;
                                    }
                                } else {
                                    no_shrink_turns = 0;
                                }
                                continue;
                            }
                        }
                    }
                    let made = guarded::assigned(
                        &plain,
                        &triggers,
                        &clauses,
                        &profiles,
                        &plus_tax,
                        plus_rows,
                        &individuals,
                        &plus_types,
                        sites.as_ref(),
                        turn,
                        Some(&shun),
                        None,
                        &s,
                    )?;
                    meter.free(words * size_of::<u64>());
                    drop(shun);
                    let Some((owned, _)) = made else {
                        meter.free(vec_bytes(&extra));
                        break;
                    };
                    let (ok, turn_shrunk) = match bound(owned, turn, cap, runs)? {
                        BoundRun::Stop => return Ok(None),
                        BoundRun::Memory => {
                            meter.free(vec_bytes(&extra));
                            break;
                        }
                        BoundRun::Folded { shrunk } => (true, shrunk),
                        BoundRun::Rejected => (false, false),
                        BoundRun::Duplicate => (true, false),
                    };
                    if !ok && !single_tried && extra.len() > 1 {
                        single_tried = true;
                        let bp = base_pick.unwrap_or(0);
                        let open = cap.open(&low_tax, &low_rows, &s)?;
                        let open_mask = open_class_profiles(&open)?;
                        meter.free(vec_bytes(&open));
                        drop(open);
                        let mask_ref = open_mask.iter().any(|&b| b).then_some(open_mask.as_slice());
                        let mut single_shrunk = false;
                        for &l in extra.iter().take(4) {
                            let shun = make_shun(&[l])?;
                            let made = guarded::assigned(
                                &plain,
                                &triggers,
                                &clauses,
                                &profiles,
                                &plus_tax,
                                plus_rows,
                                &individuals,
                                &plus_types,
                                sites.as_ref(),
                                bp,
                                Some(&shun),
                                mask_ref,
                                &s,
                            )?;
                            meter.free(words * size_of::<u64>());
                            drop(shun);
                            let Some((owned, _)) = made else {
                                continue;
                            };
                            match bound(owned, bp, cap, runs)? {
                                BoundRun::Stop => return Ok(None),
                                BoundRun::Memory => {
                                    guard_mem_over = true;
                                    break;
                                }
                                BoundRun::Folded { shrunk } => single_shrunk |= shrunk,
                                BoundRun::Rejected | BoundRun::Duplicate => {}
                            }
                        }
                        if single_shrunk {
                            no_shrink_turns = 0;
                        } else {
                            no_shrink_turns += 1;
                        }
                    } else if turn_shrunk {
                        no_shrink_turns = 0;
                    } else {
                        no_shrink_turns += 1;
                    }
                    meter.free(vec_bytes(&extra));
                    drop(extra);
                    if no_shrink_turns >= 2 {
                        break;
                    }
                }
                drop(seen_guard);
                Ok(Some(()))
            };
            match round(cap, runs) {
                // a refusal of memory ends the round and keeps the bounds it made
                Ok(_) | Err(Error::Memory { .. }) => {}
                Err(e) => return Err(e),
            }
            // the clauses, the witness run and the axioms of the bounds are dropped
            cap.settle_meter(mark, cap_before, &meter);
            Ok(cap.count > before)
        };

    if assigned_only
        && (!guardable
            || !guard(2, true, &mut cap, &mut effort.runs)?
            || cap.broken
            || cap.apart()
            || cap.has_open())
    {
        return Ok(None);
    }

    // The rows that a run of Tier D on the module of the classes left gives them, or
    // `None` when the module does not settle them.
    let settle_module = |open: &[u32],
                         cap: &Cap,
                         allow_full: bool,
                         runs: &mut usize,
                         settled: &mut usize,
                         tableau: &mut usize|
     -> Result<Option<Rows>, Error> {
        // whether the row of `owl:Thing` is open, which no class of the seed stands for
        let wide = large_ontology && open.len() > SMALL_OPEN;
        let mut top_open = false;
        let mut seed: Vec<&Class> = Vec::new();
        for &x in open {
            top_open |= x == low_rows.top;
            for c in &low_tax.node(x as usize).classes {
                if wide && !s.spend(1)? {
                    return Ok(None);
                }
                if !matches!(
                    c.as_str(),
                    crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                ) {
                    s.push(&mut seed, c)?;
                }
            }
        }
        // Layer 3: when disjoint unions preserve the terminology (`plain_roles`), try the
        // smaller bottom module of `seed` in `O \ A`. It applies whenever that module
        // names no individual.
        let mut halves: Vec<K> = Vec::new();
        let mut module: Option<Vec<&K>> = None;
        if plain_roles {
            for (i, &ax) in rows.iter().enumerate() {
                if i.is_multiple_of(RANGE_POLL_STEP) {
                    poll(limits)?;
                }
                if let Some((class, members)) = enumerated(ax) {
                    let mut tick = |_: usize| poll(limits);
                    let bytes = dl_reduce::ce_retained_bytes_poll(class, &mut tick)?
                        .saturating_add(dl_reduce::ce_retained_bytes_poll(members, &mut tick)?);
                    s.grow(bytes)?;
                    s.push(&mut halves, K::SubClassOf(class.clone(), members.clone()))?;
                }
            }
            let mut terminology: Vec<&K> = Vec::new();
            let mut half = halves.iter();
            for (i, &ax) in rows.iter().enumerate() {
                if i.is_multiple_of(RANGE_POLL_STEP) {
                    poll(limits)?;
                }
                if !logical(ax) || assertion(ax) || members_typed(ax) {
                    continue;
                }
                if enumerated(ax).is_some() {
                    if let Some(half) = half.next() {
                        s.push(&mut terminology, half)?;
                    }
                    continue;
                }
                s.push(&mut terminology, ax)?;
            }
            let stopped = OnceCell::new();
            let stop = || record_stop(limits, &stopped);
            let m = match bottom_module_refs(&terminology, &seed, &stop, &meter) {
                Ok(Some(m)) => Some(m),
                Ok(None) | Err(Stopped::Memory) => None,
                Err(Stopped::Caller) => {
                    return Err(stopped.into_inner().unwrap_or(Error::Cancelled));
                }
            };
            meter.free(vec_bytes(&terminology));
            drop(terminology);
            if let Some(m) = m {
                let mut has_ind = false;
                for (i, &ax) in m.iter().enumerate() {
                    if i.is_multiple_of(128) {
                        poll(limits)?;
                    }
                    if mentions_individual(ax) {
                        has_ind = true;
                        break;
                    }
                }
                if !has_ind {
                    module = Some(m);
                } else {
                    meter.free(vec_bytes(&m));
                }
            }
        }
        // Layer 1 (full-ontology star / bottom module): when Layer 3 skips because the
        // terminology module mentions an individual or `!plain_roles`, extract a
        // conservative-extension module of the full logical ontology (including ABox).
        // A `⊤⊥*` star module seeded with `open ∪ extra` preserves every undecided
        // subsumption `x ⊑ d` for classes `x` satisfiable in at least one upper bound,
        // and preserves unsatisfiability `u ⊑ ⊥` for any `unsat_in_all` class `u`.
        // A full `⊥`-module preserves every subsumption unconditionally when small.
        const FULL_MODULE_CAP: usize = 3500;
        let mut unsat_open: Vec<&Class> = Vec::new();
        let mut star_mode = false;
        let mut full_fallback = false;
        let mut m_full_backup: Option<HeldVec<'_, &K>> = None;
        if module.is_none() && allow_full {
            let Some(extra_nodes) = cap.extra(&low_tax, &low_rows, &s)? else {
                return Ok(None);
            };
            for &x in open {
                if cap.is_unsat_in_all(x)
                    && let Some(c) = low_tax.node(x as usize).classes.first()
                {
                    s.push(&mut unsat_open, c)?;
                }
            }
            let mut star_seed: Vec<&Class> = Vec::new();
            for &c in &seed {
                s.push(&mut star_seed, c)?;
            }
            for &l in &extra_nodes {
                for c in &low_tax.node(l as usize).classes {
                    if !matches!(
                        c.as_str(),
                        crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                    ) {
                        s.push(&mut star_seed, c)?;
                    }
                }
            }
            meter.free(vec_bytes(&extra_nodes));
            drop(extra_nodes);
            let mut logical_rows: Vec<&K> = Vec::new();
            for (i, &ax) in rows.iter().enumerate() {
                if i.is_multiple_of(RANGE_POLL_STEP) {
                    poll(limits)?;
                }
                if logical(ax) && !eliminated_datatypes.contains(&i) {
                    s.push(&mut logical_rows, ax)?;
                }
            }
            // Prefer the full bottom module directly when `unsat_open` is non-empty and
            // fits in `FULL_MODULE_CAP` (so satisfiable `unsat_open` classes still settle
            // soundly); otherwise try the smaller `⊤⊥*` star module first.
            let extract_bottom = || -> Result<Option<Vec<&K>>, Error> {
                let stopped = OnceCell::new();
                let stop = || record_stop(limits, &stopped);
                match bottom_module_refs(&logical_rows, &seed, &stop, &meter) {
                    Ok(Some(m)) => {
                        if m.len() <= FULL_MODULE_CAP {
                            Ok(Some(m))
                        } else {
                            meter.free(vec_bytes(&m));
                            Ok(None)
                        }
                    }
                    Ok(None) | Err(Stopped::Memory) => Ok(None),
                    Err(Stopped::Caller) => Err(stopped.into_inner().unwrap_or(Error::Cancelled)),
                }
            };
            if !unsat_open.is_empty()
                && let Some(m) = extract_bottom()?
            {
                m_full_backup = Some(HeldVec::new(&meter, m));
            }
            let stopped = OnceCell::new();
            let stop = || record_stop(limits, &stopped);
            let m_star = match crate::transform::star_module_refs(
                &logical_rows,
                &star_seed,
                &stop,
                &meter,
            ) {
                Ok(Some(m)) => Some(m),
                Ok(None) | Err(Stopped::Memory) => None,
                Err(Stopped::Caller) => {
                    return Err(stopped.into_inner().unwrap_or(Error::Cancelled));
                }
            };
            if let Some(m) = m_star {
                let prefer_bottom = !unsat_open.is_empty()
                    && m_full_backup
                        .as_ref()
                        .is_some_and(|b| b.vec.len() <= m.len() * 3 / 2 + 256);
                if m.len() <= FULL_MODULE_CAP && !prefer_bottom {
                    module = Some(m);
                    star_mode = true;
                    full_fallback = true;
                } else {
                    meter.free(vec_bytes(&m));
                }
            }
            if module.is_none() {
                if let Some(m) = m_full_backup.take() {
                    module = Some(m.into_vec());
                    star_mode = false;
                    full_fallback = true;
                } else if let Some(m) = extract_bottom()? {
                    module = Some(m);
                    star_mode = false;
                    full_fallback = true;
                }
            }
            meter.free(vec_bytes(&logical_rows) + vec_bytes(&star_seed));
            drop(logical_rows);
            drop(star_seed);
        }
        let Some(module) = module else {
            return Ok(None);
        };
        if wide && module.len() > max_batch_module {
            return Ok(None);
        }
        *settled = seed.len();
        // Try the SROIQ(D) tableau directly on small/medium modules before running Tier D
        // saturation on the module, avoiding doomed Tier D conclusion/memory blowups while
        // falling back to Tier D whenever the tableau declines (e.g. outside SROIQ(D)).
        const DIRECT_TABLEAU_MODULE_MIN: usize = 32;
        const DIRECT_TABLEAU_MODULE_CAP: usize = 2500;
        const DIRECT_TABLEAU_SEED_CAP: usize = 512;
        let candidates = (!cap.extras.is_empty()).then_some(cap.extras.as_slice());
        let mut tried_backup_tableau = false;
        let settle_with_tableau = |m: &[&K]| -> Result<Option<(Vec<K>, usize)>, Error> {
            let par = ParallelAdmit::new(session, retained);
            let res = with_work(&effort.tableau_work, tableau::WORK, |work| {
                tableau::settle_par(
                    m,
                    &seed,
                    top_open,
                    &low_tax,
                    &low_rows,
                    candidates,
                    work,
                    (par.threads > 1).then_some(&par),
                    &s,
                )
            });
            par.sync_peak(session);
            match res {
                Ok(found) => Ok(found),
                Err(Error::Memory { .. }) => Ok(None),
                Err(e) => Err(e),
            }
        };
        let mut run_tableau =
            |m: &[&K], backup: Option<&[&K]>| -> Result<Option<(Vec<K>, usize)>, Error> {
                let mut found = settle_with_tableau(m)?;
                let mut needs_backup = false;
                if star_mode {
                    match &found {
                        None => needs_backup = true,
                        Some((proved, _)) if !unsat_open.is_empty() => {
                            let all_unsat = unsat_open.iter().all(|c| {
                                let target = K::SubClassOf(C::Class((*c).clone()), nothing());
                                proved.contains(&target)
                            });
                            if !all_unsat {
                                if let Some((proved, _)) = found.take() {
                                    meter.free(vec_bytes(&proved).saturating_add(heap(&proved)));
                                }
                                needs_backup = true;
                            }
                        }
                        Some(_) => {}
                    }
                }
                if needs_backup
                    && !tried_backup_tableau
                    && let Some(m_full) = backup
                {
                    tried_backup_tableau = true;
                    found = settle_with_tableau(m_full)?;
                }
                Ok(found)
            };
        // Repeated splits can leave just a few class questions inside
        // a large module. Try those directly before saturating all its
        // classes. A declined tableau still takes the usual Tier D path.
        let tried_tableau_first = limits.dl_attempt_work.is_none()
            && (((DIRECT_TABLEAU_MODULE_MIN..=DIRECT_TABLEAU_MODULE_CAP).contains(&module.len())
                && seed.len() <= DIRECT_TABLEAU_SEED_CAP)
                || wide
                || cap.tableau_remainder());
        if tried_tableau_first {
            let direct = run_tableau(&module, m_full_backup.as_ref().map(|b| b.vec.as_slice()))?;
            if let Some((mut proved, tests)) = direct {
                drop(m_full_backup);
                drop((module, seed));
                drop(halves);
                *tableau = tests;
                let before_heap = heap(&proved);
                sort(&mut proved, limits)?;
                proved.dedup();
                let after_heap = heap(&proved);
                meter.free(before_heap.saturating_sub(after_heap));
                return Ok(Some(Rows::proved(proved, after_heap)));
            }
        }
        // Tier D takes a reflexive property and a self restriction only in a rooted run,
        // and a terminology module holds no individual. An interpretation is not empty,
        // so one individual of `owl:Thing` with a name of its own adds no consequence
        // about the classes, and the module's taxonomy does not list it.
        let mut diagonal = false;
        if !full_fallback {
            for (i, &ax) in module.iter().enumerate() {
                if i.is_multiple_of(128) {
                    poll(limits)?;
                }
                if diagonals(ax) {
                    diagonal = true;
                    break;
                }
            }
        }
        let root = K::ClassAssertion(
            thing(),
            Individual::Named(NamedIndividual::new(format!("{}root", guarded::OURS))),
        );
        let mut rooted: Vec<&K> = Vec::new();
        if diagonal {
            s.grow(dl_reduce::axiom_retained_heap_bytes(&root))?;
            s.reserve(&mut rooted, module.len() + 1)?;
            rooted.extend(module.iter().copied());
            rooted.push(&root);
        }
        let taken: &[&K] = if diagonal { &rooted } else { &module };
        // the module borrows the halves, which live until its run is done
        s.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
        let settled_run = match component(session, taken, beside(&meter), false, true, runs)? {
            Some(ans) => Some(ans),
            None if full_fallback => component(session, taken, beside(&meter), false, false, runs)?,
            None => None,
        };
        match settled_run {
            Some((_, true, hierarchy, _)) => {
                // For a star module, every `unsat_open` class must actually be proved
                // unsatisfiable by the module (otherwise its superclasses outside `star_seed`
                // were not preserved by the top-locality pass). Route consistent-but-open
                // star outcomes through the retained bottom-module backup before declining.
                if star_mode && !unsat_open.is_empty() {
                    let bot = hierarchy.node_of_iri(crate::vocab::OWL_NOTHING);
                    let all_unsat = unsat_open
                        .iter()
                        .all(|c| hierarchy.node_of(c).is_some() && hierarchy.node_of(c) == bot);
                    if !all_unsat {
                        drop(hierarchy);
                        if let Some(ref m_full) = m_full_backup {
                            s.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
                            let backup_run = match component(
                                session,
                                &m_full.vec,
                                beside(&meter),
                                false,
                                true,
                                runs,
                            )? {
                                Some(ans) => Some(ans),
                                None => component(
                                    session,
                                    &m_full.vec,
                                    beside(&meter),
                                    false,
                                    false,
                                    runs,
                                )?,
                            };
                            match backup_run {
                                Some((_, true, h2, _)) => {
                                    drop(m_full_backup);
                                    drop((rooted, module, seed));
                                    drop(halves);
                                    s.grow(h2.estimated_bytes())?;
                                    return Ok(Some(Rows::from_taxonomy(&h2, &meter, limits)?));
                                }
                                Some(_) => return Ok(None),
                                None => {
                                    if !tried_backup_tableau
                                        && let Some((mut proved, tests)) =
                                            settle_with_tableau(&m_full.vec)?
                                    {
                                        drop(m_full_backup);
                                        drop((rooted, module, seed));
                                        drop(halves);
                                        *tableau = tests;
                                        let before_heap = heap(&proved);
                                        sort(&mut proved, limits)?;
                                        proved.dedup();
                                        let after_heap = heap(&proved);
                                        meter.free(before_heap.saturating_sub(after_heap));
                                        return Ok(Some(Rows::proved(proved, after_heap)));
                                    }
                                    return Ok(None);
                                }
                            }
                        }
                        return Ok(None);
                    }
                }
                drop(m_full_backup);
                drop((rooted, module, seed));
                drop(halves);
                s.grow(hierarchy.estimated_bytes())?;
                Ok(Some(Rows::from_taxonomy(&hierarchy, &meter, limits)?))
            }
            // a consistent upper bound and an inconsistent module contradict each other
            Some(_) => Ok(None),
            // The run passed a bound of Tier D. The SROIQ(D) tableau decides the rows of
            // the open classes one satisfiability test at a time, for both individual-free
            // terminology modules and full-ontology star/bottom modules with nominals/ABox.
            None => {
                let found = if tried_tableau_first {
                    None
                } else {
                    run_tableau(&module, m_full_backup.as_ref().map(|b| b.vec.as_slice()))?
                };
                drop(m_full_backup);
                let Some((mut proved, tests)) = found else {
                    return Ok(None);
                };
                drop((rooted, module, seed));
                drop(halves);
                *tableau = tests;
                let before_heap = heap(&proved);
                sort(&mut proved, limits)?;
                proved.dedup();
                let after_heap = heap(&proved);
                meter.free(before_heap.saturating_sub(after_heap));
                Ok(Some(Rows::proved(proved, after_heap)))
            }
        }
    };

    let settle = |open: &[u32],
                  cap: &Cap,
                  full,
                  runs: &mut usize,
                  settled: &mut usize,
                  tableau: &mut usize| {
        settlement::with_rows(&meter, || {
            settle_module(open, cap, full, runs, settled, tableau)
        })
    };

    let counted_gap = |s: &Scratch<'_>| {
        if skip_plain_uppers {
            Ok(Some(true))
        } else {
            ScanStop::finish(has_large_object_cardinality(&triggers, s))
        }
    };

    const COUNTED_BATCH_CAP: usize = 4_096;
    // Batched signature-preserving module settlement for any combination of open class
    // subsumptions (`C ⊑ D`), `unsat_in_all` classes (with top-down bottom propagation and
    // bottom-module backup when satisfiable), and open named-individual types (`D(a)`).
    // Requires global consistency to have been proved separately (`cap.count > 0`) and
    // returns `Ok(Some(..))` ONLY when every open obligation is soundly decided.
    let settle_batched = |cap: &Cap,
                          runs: &mut usize,
                          settled_count: &mut usize,
                          tableau_tests: &mut usize|
     -> Result<Option<Rows>, Error> {
        if cap.count == 0 {
            return Ok(None);
        }
        use settlement::{Obl, Queries, retain, sort_unique};
        let run_batches = |shared_work: &mut usize| -> Result<Option<Rows>, ScanStop> {
            // Keep the wider module budget for ordinary batches. Counted probes
            // share a tableau work bound and need smaller multi-seed modules.
            let Some(large) = counted_gap(&s)? else {
                return Ok(None);
            };
            let max_batch_module = if large {
                COUNTED_BATCH_CAP
            } else {
                max_batch_module
            };
            const SINGLETON_MODULE_CAP: usize = 262_144;
            const UNSAT_BATCH_SIZE: usize = 16;
            const BACKUP_BATCH_SIZE: usize = 16;
            const QUERY_BATCH_OBLS: usize = 64;
            const QUERY_BATCH_SEEDS: usize = 64;
            const REUSE_WINDOW: usize = 4096;
            const REUSE_EXTRA_CAP: usize = 2048;
            const PER_BATCH_WORK: usize = 4_000_000;
            const PER_SINGLETON_WORK: usize = 8_000_000;

            // A consistent upper bound supplies a model for the assertions.
            // Once all types agree, the remaining queries concern classes alone.
            // Any countermodel of the individual-free terminology extends to a
            // countermodel of the ontology by disjoint union with that model.
            // All named individuals (including those checked by keys) live in
            // the latter component. Extracting from the terminology keeps the
            // tableau from rebuilding the same ABox for every class test.
            let classes_only = plain_roles && individual_free_terminology && !cap.apart();
            let mut logical_rows: Vec<&K> = Vec::new();
            for (i, &ax) in rows.iter().enumerate() {
                s.scan_step()?;
                if logical(ax)
                    && !eliminated_datatypes.contains(&i)
                    && !(classes_only && assertion(ax))
                {
                    s.push(&mut logical_rows, ax)?;
                }
            }
            let stopped = OnceCell::new();
            let stop = || record_stop(limits, &stopped);
            let mut loc = match LocalityIndex::build(&logical_rows, &stop, &meter) {
                Ok(ix) => ix,
                Err(Stopped::Memory) => return Ok(None),
                Err(Stopped::Caller) => {
                    return Err(stopped.into_inner().unwrap_or(Error::Cancelled).into());
                }
            };
            let mut proofs = settlement::Proofs::new(&s);
            let mut proved_all: Vec<K> = Vec::new();

            let mut total_tests = 0usize;
            let mut total_settled = 0usize;

            let push_proved = |proved_all: &mut Vec<K>, ax: K| -> Result<(), Error> {
                s.grow(dl_reduce::axiom_retained_heap_bytes(&ax))?;
                s.push(proved_all, ax)
            };

            // Collect `unsat_nodes` ordered top-down (ancestors before descendants) so
            // subsequent queries can inherit a proof of `⊑ ⊥` from an ancestor.
            let mut unsat_nodes: Vec<u32> = Vec::new();
            for (x, node) in low_tax.nodes().iter().enumerate() {
                s.scan_step()?;
                let x = x as u32;
                if x == low_rows.bottom || node.classes.is_empty() {
                    continue;
                }
                if cap.is_unsat_in_all(x) {
                    s.push(&mut unsat_nodes, x)?;
                }
            }
            let rank = |x: u32| (low_rows.above[x as usize].len(), x);
            dl_rules::sort_polled_by(&mut unsat_nodes, |&a, &b| rank(a) < rank(b), &mut |_| {
                s.scan_step()
            })?;

            if unsat_nodes.len() > 2048 {
                loc.free(&meter);
                return Ok(None);
            }
            // Phase 1a: settle `unsat_nodes` top-down. Try a pruned bottom module first so
            // satisfiable classes settle both satisfiability and their full subsumption row
            // in one pass without re-running in Phase 1b; fall back to star modules only if
            // a singleton's bottom module exceeds the cap.
            let mut need_bottom_backup: Vec<u32> = Vec::new();
            let mut unsat_queue = Vec::new();
            for part in unsat_nodes.chunks_mut(UNSAT_BATCH_SIZE).rev() {
                s.scan_step()?;
                s.push(&mut unsat_queue, part)?;
            }
            let par_threads = if limits.charge.is_some() {
                1
            } else {
                threads_of(limits).clamp(1, 8)
            };
            let mut no_parallel_singleton: FxHashSet<u32> = FxHashSet::default();
            while !unsat_queue.is_empty() {
                poll(limits)?;
                // Parallel wave when 2+ batches are ready in `unsat_queue`.
                if par_threads > 1
                    && unsat_queue.len() >= 2
                    && limits.dl_attempt_work.is_none()
                    && *shared_work > 0
                {
                    struct UnsatTask<'a, 'b> {
                        batch: &'b mut [u32],
                        module: crate::transform::ExtractedModule<'a>,
                        pruned: Option<Vec<&'a K>>,
                        is_bottom: bool,
                        slice_cap: usize,
                    }
                    struct UnsatWaveOut {
                        proved: Vec<K>,
                        proved_unsat: Vec<u32>,
                        sat_unsat_open: Vec<u32>,
                        settled_unsat: Vec<u32>,
                        complete: bool,
                        tests: usize,
                    }
                    let mut wave_buffers = Held::new(s.meter);
                    let mut wave: Vec<UnsatTask<'_, '_>> = Vec::new();
                    wave_buffers.reserve_vec(&mut wave, par_threads, &s)?;
                    let mut deferred_serial: Vec<&mut [u32]> = Vec::new();
                    while wave.len() < par_threads {
                        let Some(mut batch) = unsat_queue.pop() else {
                            break;
                        };
                        retain(&mut batch, &s, |x| {
                            Ok(!proofs.inherits(x, low_rows.bottom, &low_rows, &s)?)
                        })?;
                        if batch.is_empty() {
                            continue;
                        }
                        if batch.len() == 1 && no_parallel_singleton.contains(&batch[0]) {
                            wave_buffers.push_vec(&mut deferred_serial, batch, &s)?;
                            continue;
                        }
                        let mut seeds = Held::new(&meter);
                        let mut seed_iris = Vec::new();
                        for &x in batch.iter() {
                            s.scan_step()?;
                            if let Some(c) = low_tax.node(x as usize).classes.first() {
                                seeds.push_vec(&mut seed_iris, c.as_str(), &s)?;
                            }
                        }
                        let cap_limit = if batch.len() > 1 {
                            Some(max_batch_module)
                        } else {
                            Some(SINGLETON_MODULE_CAP)
                        };
                        let stopped = OnceCell::new();
                        let stop = || record_stop(limits, &stopped);
                        let mut is_bottom = true;
                        let extracted =
                            match loc.bottom_module_iris(&seed_iris, cap_limit, &stop, &meter) {
                                Ok(m) => m,
                                Err(Stopped::Memory) => None,
                                Err(Stopped::Caller) => {
                                    for mut t in wave {
                                        if let Some(p) = t.pruned {
                                            meter.free(vec_bytes(&p));
                                        }
                                        t.module.free(&meter);
                                    }
                                    loc.free(&meter);
                                    return Err(stopped
                                        .into_inner()
                                        .unwrap_or(Error::Cancelled)
                                        .into());
                                }
                            };
                        let extracted = match extracted {
                            Some(m) => Some(m),
                            None if batch.len() > 1 => {
                                settlement::split(batch, &mut unsat_queue, &s)?;
                                continue;
                            }
                            None => {
                                is_bottom = false;
                                match loc.star_module_iris(&seed_iris, cap_limit, &stop, &meter) {
                                    Ok(m) => m,
                                    Err(Stopped::Memory) => None,
                                    Err(Stopped::Caller) => {
                                        for mut t in wave {
                                            if let Some(p) = t.pruned {
                                                meter.free(vec_bytes(&p));
                                            }
                                            t.module.free(&meter);
                                        }
                                        loc.free(&meter);
                                        return Err(stopped
                                            .into_inner()
                                            .unwrap_or(Error::Cancelled)
                                            .into());
                                    }
                                }
                            }
                        };
                        let Some(mut m) = extracted else {
                            for mut t in wave {
                                if let Some(p) = t.pruned {
                                    meter.free(vec_bytes(&p));
                                }
                                t.module.free(&meter);
                            }
                            loc.free(&meter);
                            return Ok(None);
                        };
                        let pruned = if is_bottom {
                            match prune_disconnected_abox(&m.axioms, &s) {
                                Ok(p) => p.map(HeldVec::into_vec),
                                Err(e) => {
                                    m.free(&meter);
                                    for mut t in wave {
                                        if let Some(p) = t.pruned {
                                            meter.free(vec_bytes(&p));
                                        }
                                        t.module.free(&meter);
                                    }
                                    loc.free(&meter);
                                    return Err(e.into());
                                }
                            }
                        } else {
                            None
                        };
                        let slice_cap = if batch.len() > 1 {
                            PER_BATCH_WORK
                                .max(batch.len().saturating_mul(1_500_000))
                                .min(48_000_000)
                        } else {
                            PER_SINGLETON_WORK
                        };
                        wave.push(UnsatTask {
                            batch,
                            module: m,
                            pruned,
                            is_bottom,
                            slice_cap,
                        });
                    }
                    for b in deferred_serial {
                        s.push(&mut unsat_queue, b)?;
                    }
                    if wave.len() >= 2 {
                        let par = ParallelAdmit::new(session, retained);
                        let dispatched =
                            par.dispatch(wave.len(), shared_work, &s, |i, ws, budget| {
                                let task = &wave[i];
                                let low_tax = &low_tax;
                                let low_rows = &low_rows;
                                let individuals = &individuals;

                                let mod_axioms: &[&K] =
                                    task.pruned.as_deref().unwrap_or(&task.module.axioms);
                                let bq = tableau::BatchQueries {
                                    top_candidates: &[],
                                    class_pairs: &[],
                                    unsat_nodes: task.batch,
                                    ind_pairs: &[],
                                    is_bottom_module: task.is_bottom,
                                };
                                let mut slice = (*budget).min(task.slice_cap);
                                let before_slice = slice;
                                let answer = tableau::settle_batch(
                                    mod_axioms,
                                    &bq,
                                    low_tax,
                                    low_rows,
                                    individuals,
                                    &mut slice,
                                    ws,
                                );
                                *budget -= before_slice - slice;
                                match answer {
                                    Ok(Some(mut res)) => {
                                        let proved = res.take_proof();
                                        Ok(Some(UnsatWaveOut {
                                            proved,
                                            proved_unsat: res.proved_unsat,
                                            sat_unsat_open: res.sat_unsat_open,
                                            settled_unsat: res.settled_unsat,
                                            complete: res.complete,
                                            tests: res.tests,
                                        }))
                                    }
                                    Ok(None) | Err(Error::Memory { .. }) => Ok(None),
                                    Err(e) => Err(e),
                                }
                            });
                        par.sync_peak(session);
                        let (results, mut outputs) = dispatched?;
                        let mut wave_err: Option<Error> = None;
                        let mut fallback_singletons: Vec<&mut [u32]> = Vec::new();
                        for (mut task, res) in wave.into_iter().zip(results) {
                            let mut batch = task.batch;
                            let is_bottom = task.is_bottom;
                            if let Some(p) = task.pruned {
                                meter.free(vec_bytes(&p));
                            }
                            task.module.free(&meter);
                            if wave_err.is_some() {
                                continue;
                            }
                            let tab_res = match res {
                                Ok(r) => r,
                                Err(e) => {
                                    wave_err = Some(e);
                                    continue;
                                }
                            };
                            if let Some(res) = tab_res {
                                total_tests += res.tests;
                                for u in res.proved_unsat {
                                    proofs.insert(u, low_rows.bottom, &s)?;
                                }
                                if !is_bottom {
                                    for u in res.sat_unsat_open {
                                        if !proofs.inherits(u, low_rows.bottom, &low_rows, &s)?
                                            && let Err(e) = s.push(&mut need_bottom_backup, u)
                                        {
                                            wave_err = Some(e);
                                            break;
                                        }
                                    }
                                }
                                if wave_err.is_some() {
                                    continue;
                                }
                                settlement::append_worker(
                                    &mut proved_all,
                                    res.proved,
                                    &mut outputs,
                                    &s,
                                )?;
                                if res.complete {
                                    total_settled += batch.len();
                                    continue;
                                }
                                let mut settled_unsat = res.settled_unsat;
                                settled_unsat.sort_unstable();
                                let before_len = batch.len();
                                retain(&mut batch, &s, |x| {
                                    Ok(settled_unsat.binary_search(&x).is_err()
                                        && !proofs.inherits(x, low_rows.bottom, &low_rows, &s)?)
                                })?;
                                total_settled += before_len.saturating_sub(batch.len());
                                if batch.is_empty() {
                                    continue;
                                }
                                if batch.len() < before_len {
                                    if batch.len() <= 8 {
                                        for x in batch.chunks_mut(1).rev() {
                                            s.push(&mut unsat_queue, x)?;
                                        }
                                    } else {
                                        settlement::split(batch, &mut unsat_queue, &s)?;
                                    }
                                    continue;
                                }
                            }
                            if batch.len() > 1 {
                                settlement::split(batch, &mut unsat_queue, &s)?;
                            } else {
                                s.hash_set_insert(&mut no_parallel_singleton, batch[0])?;
                                wave_buffers.push_vec(&mut fallback_singletons, batch, &s)?;
                            }
                        }
                        if let Some(e) = wave_err {
                            loc.free(&meter);
                            return Err(e.into());
                        }
                        for batch in fallback_singletons {
                            s.push(&mut unsat_queue, batch)?;
                        }
                        continue;
                    } else if let Some(mut task) = wave.pop() {
                        if let Some(p) = task.pruned {
                            meter.free(vec_bytes(&p));
                        }
                        task.module.free(&meter);
                        s.push(&mut unsat_queue, task.batch)?;
                    }
                }
                let Some(mut batch) = unsat_queue.pop() else {
                    break;
                };
                retain(&mut batch, &s, |x| {
                    Ok(!proofs.inherits(x, low_rows.bottom, &low_rows, &s)?)
                })?;
                if batch.is_empty() {
                    continue;
                }
                if *shared_work == 0 && limits.dl_attempt_work.is_none() {
                    loc.free(&meter);
                    return Ok(None);
                }
                let mut seeds = Held::new(&meter);
                let mut seed_iris = Vec::new();
                for &x in batch.iter() {
                    s.scan_step()?;
                    if let Some(c) = low_tax.node(x as usize).classes.first() {
                        seeds.push_vec(&mut seed_iris, c.as_str(), &s)?;
                    }
                }
                let cap_limit = if batch.len() > 1 {
                    Some(max_batch_module)
                } else {
                    Some(SINGLETON_MODULE_CAP)
                };
                let stopped = OnceCell::new();
                let stop = || record_stop(limits, &stopped);
                let mut is_bottom = true;
                let extracted = match loc.bottom_module_iris(&seed_iris, cap_limit, &stop, &meter) {
                    Ok(m) => m,
                    Err(Stopped::Memory) => None,
                    Err(Stopped::Caller) => {
                        loc.free(&meter);
                        return Err(stopped.into_inner().unwrap_or(Error::Cancelled).into());
                    }
                };
                let extracted = match extracted {
                    Some(m) => Some(m),
                    None if batch.len() > 1 => {
                        settlement::split(batch, &mut unsat_queue, &s)?;
                        continue;
                    }
                    None => {
                        is_bottom = false;
                        match loc.star_module_iris(&seed_iris, cap_limit, &stop, &meter) {
                            Ok(m) => m,
                            Err(Stopped::Memory) => None,
                            Err(Stopped::Caller) => {
                                loc.free(&meter);
                                return Err(stopped
                                    .into_inner()
                                    .unwrap_or(Error::Cancelled)
                                    .into());
                            }
                        }
                    }
                };
                let Some(mut m) = extracted else {
                    loc.free(&meter);
                    return Ok(None);
                };
                let pruned_mod = if is_bottom {
                    match prune_disconnected_abox(&m.axioms, &s) {
                        Ok(p) => p,
                        Err(e) => {
                            m.free(&meter);
                            loc.free(&meter);
                            return Err(e.into());
                        }
                    }
                } else {
                    None
                };
                let mod_axioms: &[&K] = pruned_mod.as_deref().unwrap_or(&m.axioms);
                let bq = tableau::BatchQueries {
                    top_candidates: &[],
                    class_pairs: &[],
                    unsat_nodes: batch,
                    ind_pairs: &[],
                    is_bottom_module: is_bottom,
                };
                let tab_res = if limits.dl_attempt_work.is_none() {
                    let slice_cap = if batch.len() > 1 {
                        PER_BATCH_WORK
                            .max(batch.len().saturating_mul(1_500_000))
                            .min(48_000_000)
                    } else {
                        PER_SINGLETON_WORK
                    };
                    let mut slice = (*shared_work).min(slice_cap);
                    let before_slice = slice;
                    let r = tableau::settle_batch(
                        mod_axioms,
                        &bq,
                        &low_tax,
                        &low_rows,
                        &individuals,
                        &mut slice,
                        &s,
                    );
                    *shared_work = shared_work.saturating_sub(before_slice - slice);
                    match r {
                        Ok(r) => r,
                        Err(Error::Memory { .. }) => None,
                        Err(e) => {
                            m.free(&meter);
                            loc.free(&meter);
                            return Err(e.into());
                        }
                    }
                } else {
                    None
                };
                if let Some(res) = tab_res {
                    total_tests += res.tests;
                    for u in res.proved_unsat {
                        proofs.insert(u, low_rows.bottom, &s)?;
                    }
                    if !is_bottom {
                        for u in res.sat_unsat_open {
                            if !proofs.inherits(u, low_rows.bottom, &low_rows, &s)? {
                                s.push(&mut need_bottom_backup, u)?;
                            }
                        }
                    }
                    res.proved.transfer_batch(&mut proved_all, &s)?;
                    if res.complete {
                        total_settled += batch.len();
                        m.free(&meter);
                        continue;
                    }
                    let mut settled_unsat = res.settled_unsat;
                    settled_unsat.sort_unstable();
                    let before_len = batch.len();
                    retain(&mut batch, &s, |x| {
                        Ok(settled_unsat.binary_search(&x).is_err()
                            && !proofs.inherits(x, low_rows.bottom, &low_rows, &s)?)
                    })?;
                    total_settled += before_len.saturating_sub(batch.len());
                    if batch.is_empty() {
                        m.free(&meter);
                        continue;
                    }
                    if batch.len() < before_len {
                        m.free(&meter);
                        if batch.len() <= 8 {
                            for x in batch.chunks_mut(1).rev() {
                                s.push(&mut unsat_queue, x)?;
                            }
                        } else {
                            settlement::split(batch, &mut unsat_queue, &s)?;
                        }
                        continue;
                    }
                }
                if batch.len() > 1 {
                    m.free(&meter);
                    settlement::split(batch, &mut unsat_queue, &s)?;
                    continue;
                }
                // Singleton fallback: Tier D on the module.
                let x = batch[0];
                let c_cls = &low_tax.node(x as usize).classes[0];
                let td = match component(session, mod_axioms, beside(&meter), false, true, runs)? {
                    Some(ans) => Some(ans),
                    None => component(session, mod_axioms, beside(&meter), false, false, runs)?,
                };
                m.free(&meter);
                let Some((state, true, hierarchy, _)) = td else {
                    loc.free(&meter);
                    return Ok(None);
                };
                total_settled += 1;
                drop(state);
                let mut hierarchy_charge = Held::new(&meter);
                hierarchy_charge.grow(hierarchy.estimated_bytes(), &s)?;
                let bot = hierarchy.node_of_iri(crate::vocab::OWL_NOTHING);
                if hierarchy.node_of(c_cls).is_some() && hierarchy.node_of(c_cls) == bot {
                    proofs.insert(x, low_rows.bottom, &s)?;
                    push_proved(
                        &mut proved_all,
                        K::SubClassOf(C::Class(c_cls.clone()), nothing()),
                    )?;
                } else if is_bottom {
                    let h_rows = Rows::from_taxonomy(&hierarchy, &meter, limits)?;
                    MeteredAxioms {
                        meter: &meter,
                        heap: h_rows.bytes() - vec_bytes(&h_rows.axioms),
                        axioms: h_rows.axioms,
                    }
                    .transfer_batch(&mut proved_all, &s)?;
                } else {
                    s.push(&mut need_bottom_backup, x)?;
                }
            }

            // Phase 1b: bottom-module backup for any `unsat_in_all` class proved satisfiable.
            sort_unique(&mut need_bottom_backup, &s)?;
            let mut backup_queue = Vec::new();
            for part in need_bottom_backup.chunks_mut(BACKUP_BATCH_SIZE).rev() {
                s.scan_step()?;
                s.push(&mut backup_queue, part)?;
            }
            while let Some(mut batch) = backup_queue.pop() {
                poll(limits)?;
                retain(&mut batch, &s, |x| {
                    Ok(!proofs.inherits(x, low_rows.bottom, &low_rows, &s)?)
                })?;
                if batch.is_empty() {
                    continue;
                }
                if *shared_work == 0 && limits.dl_attempt_work.is_none() {
                    loc.free(&meter);
                    return Ok(None);
                }
                let mut seeds = Held::new(&meter);
                let mut seed_iris = Vec::new();
                for &x in batch.iter() {
                    s.scan_step()?;
                    if let Some(c) = low_tax.node(x as usize).classes.first() {
                        seeds.push_vec(&mut seed_iris, c.as_str(), &s)?;
                    }
                }
                let cap_limit = if batch.len() > 1 {
                    Some(max_batch_module)
                } else {
                    Some(SINGLETON_MODULE_CAP)
                };
                let stopped = OnceCell::new();
                let stop = || record_stop(limits, &stopped);
                let extracted = match loc.bottom_module_iris(&seed_iris, cap_limit, &stop, &meter) {
                    Ok(m) => m,
                    Err(Stopped::Memory) => None,
                    Err(Stopped::Caller) => {
                        loc.free(&meter);
                        return Err(stopped.into_inner().unwrap_or(Error::Cancelled).into());
                    }
                };
                let Some(mut m) = extracted else {
                    if batch.len() > 1 {
                        settlement::split(batch, &mut backup_queue, &s)?;
                        continue;
                    }
                    loc.free(&meter);
                    return Ok(None);
                };
                let pruned_backup = match prune_disconnected_abox(&m.axioms, &s) {
                    Ok(p) => p,
                    Err(e) => {
                        m.free(&meter);
                        loc.free(&meter);
                        return Err(e.into());
                    }
                };
                let backup_axioms: &[&K] = pruned_backup.as_deref().unwrap_or(&m.axioms);
                let bq = tableau::BatchQueries {
                    top_candidates: &[],
                    class_pairs: &[],
                    unsat_nodes: batch,
                    ind_pairs: &[],
                    is_bottom_module: true,
                };
                let tab_res = if limits.dl_attempt_work.is_none() {
                    let slice_cap = if batch.len() > 1 {
                        PER_BATCH_WORK
                            .max(batch.len().saturating_mul(1_500_000))
                            .min(48_000_000)
                    } else {
                        PER_SINGLETON_WORK
                    };
                    let mut slice = (*shared_work).min(slice_cap);
                    let before_slice = slice;
                    let r = tableau::settle_batch(
                        backup_axioms,
                        &bq,
                        &low_tax,
                        &low_rows,
                        &individuals,
                        &mut slice,
                        &s,
                    );
                    *shared_work = shared_work.saturating_sub(before_slice - slice);
                    match r {
                        Ok(r) => r,
                        Err(Error::Memory { .. }) => None,
                        Err(e) => {
                            m.free(&meter);
                            loc.free(&meter);
                            return Err(e.into());
                        }
                    }
                } else {
                    None
                };
                if let Some(res) = tab_res {
                    total_tests += res.tests;
                    for u in res.proved_unsat {
                        proofs.insert(u, low_rows.bottom, &s)?;
                    }
                    res.proved.transfer_batch(&mut proved_all, &s)?;
                    if res.complete {
                        m.free(&meter);
                        continue;
                    }
                    let mut settled_unsat = res.settled_unsat;
                    settled_unsat.sort_unstable();
                    let before_len = batch.len();
                    retain(&mut batch, &s, |x| {
                        Ok(settled_unsat.binary_search(&x).is_err()
                            && !proofs.inherits(x, low_rows.bottom, &low_rows, &s)?)
                    })?;
                    if batch.is_empty() {
                        m.free(&meter);
                        continue;
                    }
                    if batch.len() < before_len {
                        m.free(&meter);
                        if batch.len() <= 8 {
                            for x in batch.chunks_mut(1).rev() {
                                s.push(&mut backup_queue, x)?;
                            }
                        } else {
                            settlement::split(batch, &mut backup_queue, &s)?;
                        }
                        continue;
                    }
                }
                if batch.len() > 1 {
                    m.free(&meter);
                    settlement::split(batch, &mut backup_queue, &s)?;
                    continue;
                }
                let x = batch[0];
                let td = match component(session, &m.axioms, beside(&meter), false, true, runs)? {
                    Some(ans) => Some(ans),
                    None => component(session, &m.axioms, beside(&meter), false, false, runs)?,
                };
                m.free(&meter);
                let Some((state, true, hierarchy, _)) = td else {
                    loc.free(&meter);
                    return Ok(None);
                };
                let c_cls = &low_tax.node(x as usize).classes[0];
                drop(state);
                let mut hierarchy_charge = Held::new(&meter);
                hierarchy_charge.grow(hierarchy.estimated_bytes(), &s)?;
                let bot = hierarchy.node_of_iri(crate::vocab::OWL_NOTHING);
                if hierarchy.node_of(c_cls).is_some() && hierarchy.node_of(c_cls) == bot {
                    proofs.insert(x, low_rows.bottom, &s)?;
                    push_proved(
                        &mut proved_all,
                        K::SubClassOf(C::Class(c_cls.clone()), nothing()),
                    )?;
                } else {
                    let h_rows = Rows::from_taxonomy(&hierarchy, &meter, limits)?;
                    MeteredAxioms {
                        meter: &meter,
                        heap: h_rows.bytes() - vec_bytes(&h_rows.axioms),
                        axioms: h_rows.axioms,
                    }
                    .transfer_batch(&mut proved_all, &s)?;
                }
            }

            // Phase 2: settle remaining satisfiable class subsumptions (`C ⊑ D`), `owl:Thing`,
            // and open named-individual types (`D(a)`) in shared-signature star-module batches.
            let mut obls: Vec<Obl> = Vec::new();
            for (x, node) in low_tax.nodes().iter().enumerate() {
                s.scan_step()?;
                let x = x as u32;
                if x == low_rows.bottom || node.classes.is_empty() {
                    continue;
                }
                if let Some(cands) = &cap.extras[x as usize]
                    && !cands.is_empty()
                    && !proofs.inherits(x, low_rows.bottom, &low_rows, &s)?
                {
                    for &d in cands {
                        s.scan_step()?;
                        if !low_rows.has(x, d) {
                            if x == low_rows.top {
                                s.push(&mut obls, Obl::Top(d))?;
                            } else {
                                s.push(&mut obls, Obl::Sub(x, d))?;
                            }
                        }
                    }
                }
            }
            if let Some(et) = &cap.extra_types {
                for &p in et {
                    s.scan_step()?;
                    let ind_idx = (p >> 32) as usize;
                    let d = (p & u32::MAX as u64) as u32;
                    if ind_idx < individuals.len()
                        && d != low_rows.top
                        && d != low_rows.bottom
                        && !low_tax.node(d as usize).classes.is_empty()
                    {
                        s.push(&mut obls, Obl::Ind(ind_idx, d))?;
                    }
                }
            }
            // Group obligations top-down by ancestor count and target class so proving
            // `A ⊑ D` automatically settles all descendants of `A` and batches share signatures.
            dl_rules::sort_polled_by(
                &mut obls,
                |a, b| a.key(&low_rows) < b.key(&low_rows),
                &mut |_| s.scan_step(),
            )?;
            s.grow(obls.len())?;
            let mut obl_settled = vec![false; obls.len()];
            let mut indices = Vec::new();
            s.reserve(&mut indices, obls.len())?;
            for idx in 0..obls.len() {
                s.scan_step()?;
                indices.push(idx);
            }
            let mut worklist = Vec::new();
            let mut rest = indices.as_mut_slice();
            {
                let mut seeds = Held::new(&meter);
                let mut cur_seeds = FxHashSet::default();
                while !rest.is_empty() {
                    let mut len = 0;
                    for &idx in rest.iter().take(QUERY_BATCH_OBLS) {
                        s.scan_step()?;
                        for name in obls[idx].seeds(&low_tax, &individuals) {
                            seeds.insert_set(&mut cur_seeds, name, &s)?;
                        }
                        len += 1;
                        if cur_seeds.len() >= QUERY_BATCH_SEEDS {
                            break;
                        }
                    }
                    let (batch, tail) = rest.split_at_mut(len);
                    rest = tail;
                    s.push(&mut worklist, batch)?;
                    cur_seeds.clear();
                }
            }
            for i in 0..worklist.len() / 2 {
                s.scan_step()?;
                let back = worklist.len() - 1 - i;
                worklist.swap(i, back);
            }
            let pending = |batch: &mut &mut [usize],
                           settled: &mut [bool],
                           proofs: &settlement::Proofs<'_>| {
                retain(batch, &s, |i| {
                    if !settled[i]
                        && let Obl::Sub(x, d) = obls[i]
                    {
                        settled[i] = proofs.answers(x, d, &low_rows, &s)?;
                    }
                    Ok(!settled[i])
                })
            };
            let apply = |indices: &[usize],
                         settled: &mut [bool],
                         complete,
                         pairs,
                         proofs: &settlement::Proofs<'_>| {
                settlement::apply_evidence(
                    &obls, indices, settled, complete, pairs, proofs, &low_rows, &s,
                )
            };
            let mut next_scan = 0usize;
            let mut no_parallel_obl: FxHashSet<usize> = FxHashSet::default();
            while !worklist.is_empty() {
                poll(limits)?;
                if par_threads > 1
                    && worklist.len() >= 2
                    && limits.dl_attempt_work.is_none()
                    && *shared_work > 0
                {
                    struct QueryTask<'a, 'b> {
                        batch_idxs: &'b mut [usize],
                        module: crate::transform::ExtractedModule<'a>,
                        queries: Queries,
                        slice_cap: usize,
                    }
                    struct QueryWaveOut {
                        proved: Vec<K>,
                        proved_unsat: Vec<u32>,
                        settled_class_pairs: Vec<(u32, u32)>,
                        complete: bool,
                        tests: usize,
                    }
                    let mut wave_buffers = Held::new(s.meter);
                    let mut wave: Vec<QueryTask<'_, '_>> = Vec::new();
                    wave_buffers.reserve_vec(&mut wave, par_threads, &s)?;
                    let mut deferred_serial: Vec<&mut [usize]> = Vec::new();
                    while wave.len() < par_threads {
                        let Some(mut batch_idxs) = worklist.pop() else {
                            break;
                        };
                        pending(&mut batch_idxs, &mut obl_settled, &proofs)?;
                        if batch_idxs.is_empty() {
                            continue;
                        }
                        if batch_idxs.len() == 1 && no_parallel_obl.contains(&batch_idxs[0]) {
                            wave_buffers.push_vec(&mut deferred_serial, batch_idxs, &s)?;
                            continue;
                        }
                        let mut seeds = Held::new(&meter);
                        let mut seed_iris = Vec::new();
                        for &idx in batch_idxs.iter() {
                            s.scan_step()?;
                            for name in obls[idx].seeds(&low_tax, &individuals) {
                                seeds.push_vec(&mut seed_iris, name, &s)?;
                            }
                        }
                        sort_unique(&mut seed_iris, &s)?;
                        let cap_limit = if batch_idxs.len() > 1 {
                            Some(max_batch_module)
                        } else {
                            Some(SINGLETON_MODULE_CAP)
                        };
                        let stopped = OnceCell::new();
                        let stop = || record_stop(limits, &stopped);
                        let extracted =
                            match loc.star_module_iris(&seed_iris, cap_limit, &stop, &meter) {
                                Ok(m) => m,
                                Err(Stopped::Memory) => None,
                                Err(Stopped::Caller) => {
                                    for mut t in wave {
                                        t.module.free(&meter);
                                    }
                                    loc.free(&meter);
                                    return Err(stopped
                                        .into_inner()
                                        .unwrap_or(Error::Cancelled)
                                        .into());
                                }
                            };
                        let Some(m) = extracted else {
                            if batch_idxs.len() > 1 {
                                settlement::split(batch_idxs, &mut worklist, &s)?;
                                continue;
                            }
                            for mut t in wave {
                                t.module.free(&meter);
                            }
                            loc.free(&meter);
                            return Ok(None);
                        };
                        let queries =
                            Queries::group(&obls, batch_idxs, &low_rows, &mut wave_buffers, &s)?;
                        let slice_cap = if batch_idxs.len() > 1 {
                            PER_BATCH_WORK
                                .max(batch_idxs.len().saturating_mul(250_000))
                                .min(128_000_000)
                        } else {
                            PER_SINGLETON_WORK
                        };
                        wave.push(QueryTask {
                            batch_idxs,
                            module: m,
                            queries,
                            slice_cap,
                        });
                    }
                    for b in deferred_serial {
                        s.push(&mut worklist, b)?;
                    }
                    if wave.len() >= 2 {
                        let par = ParallelAdmit::new(session, retained);
                        let dispatched =
                            par.dispatch(wave.len(), shared_work, &s, |i, ws, budget| {
                                let task = &wave[i];
                                let low_tax = &low_tax;
                                let low_rows = &low_rows;
                                let individuals = &individuals;

                                let bq = task.queries.as_batch();
                                let mut slice = (*budget).min(task.slice_cap);
                                let before_slice = slice;
                                let answer = tableau::settle_batch(
                                    &task.module.axioms,
                                    &bq,
                                    low_tax,
                                    low_rows,
                                    individuals,
                                    &mut slice,
                                    ws,
                                );
                                *budget -= before_slice - slice;
                                match answer {
                                    Ok(Some(mut res)) => {
                                        let proved = res.take_proof();
                                        Ok(Some(QueryWaveOut {
                                            proved,
                                            proved_unsat: res.proved_unsat,
                                            settled_class_pairs: res.settled_class_pairs,
                                            complete: res.complete,
                                            tests: res.tests,
                                        }))
                                    }
                                    Ok(None) | Err(Error::Memory { .. }) => Ok(None),
                                    Err(e) => Err(e),
                                }
                            });
                        par.sync_peak(session);
                        let (results, mut outputs) = dispatched?;
                        let mut wave_err: Option<Error> = None;
                        let mut fallback_singletons: Vec<&mut [usize]> = Vec::new();
                        for (mut task, res) in wave.into_iter().zip(results) {
                            task.module.free(&meter);
                            if wave_err.is_some() {
                                continue;
                            }
                            let tab_res = match res {
                                Ok(r) => r,
                                Err(e) => {
                                    wave_err = Some(e);
                                    continue;
                                }
                            };
                            if let Some(res) = tab_res {
                                total_tests += res.tests;
                                for u in res.proved_unsat {
                                    proofs.insert(u, low_rows.bottom, &s)?;
                                }
                                proofs.record(res.proved.as_slice(), &low_tax, &s)?;
                                settlement::append_worker(
                                    &mut proved_all,
                                    res.proved,
                                    &mut outputs,
                                    &s,
                                )?;
                                total_settled += apply(
                                    task.batch_idxs,
                                    &mut obl_settled,
                                    res.complete,
                                    res.settled_class_pairs,
                                    &proofs,
                                )?;
                                let before_len = task.batch_idxs.len();
                                retain(&mut task.batch_idxs, &s, |idx| Ok(!obl_settled[idx]))?;
                                if task.batch_idxs.is_empty() {
                                    continue;
                                }
                                if task.batch_idxs.len() < before_len {
                                    s.push(&mut worklist, task.batch_idxs)?;
                                    continue;
                                }
                            }
                            if task.batch_idxs.len() > 1 {
                                settlement::split(task.batch_idxs, &mut worklist, &s)?;
                            } else {
                                s.hash_set_insert(&mut no_parallel_obl, task.batch_idxs[0])?;
                                wave_buffers.push_vec(
                                    &mut fallback_singletons,
                                    task.batch_idxs,
                                    &s,
                                )?;
                            }
                        }
                        if let Some(e) = wave_err {
                            loc.free(&meter);
                            return Err(e.into());
                        }
                        for b in fallback_singletons {
                            s.push(&mut worklist, b)?;
                        }
                        continue;
                    } else if let Some(mut task) = wave.pop() {
                        task.module.free(&meter);
                        s.push(&mut worklist, task.batch_idxs)?;
                    }
                }
                let Some(mut batch_idxs) = worklist.pop() else {
                    break;
                };
                pending(&mut batch_idxs, &mut obl_settled, &proofs)?;
                if batch_idxs.is_empty() {
                    continue;
                }
                let mut seeds = Held::new(&meter);
                let mut seed_iris = Vec::new();
                for &idx in batch_idxs.iter() {
                    s.scan_step()?;
                    for name in obls[idx].seeds(&low_tax, &individuals) {
                        seeds.push_vec(&mut seed_iris, name, &s)?;
                    }
                }
                sort_unique(&mut seed_iris, &s)?;
                let cap_limit = if batch_idxs.len() > 1 {
                    Some(max_batch_module)
                } else {
                    Some(SINGLETON_MODULE_CAP)
                };
                let stopped = OnceCell::new();
                let stop = || record_stop(limits, &stopped);
                let extracted = match loc.star_module_iris(&seed_iris, cap_limit, &stop, &meter) {
                    Ok(m) => m,
                    Err(Stopped::Memory) => None,
                    Err(Stopped::Caller) => {
                        loc.free(&meter);
                        return Err(stopped.into_inner().unwrap_or(Error::Cancelled).into());
                    }
                };
                let Some(mut m) = extracted else {
                    if batch_idxs.len() > 1 {
                        settlement::split(batch_idxs, &mut worklist, &s)?;
                        continue;
                    }
                    loc.free(&meter);
                    return Ok(None);
                };

                // Opportunistically pull in pending obligations whose ENTIRE query
                // signature (both subject and target) is preserved by `m`.
                let mut scratch = Held::new(&meter);
                let mut combined = Vec::new();
                for &idx in batch_idxs.iter() {
                    s.scan_step()?;
                    scratch.push_vec(&mut combined, idx, &s)?;
                }
                while next_scan < obls.len() && obl_settled[next_scan] {
                    s.scan_step()?;
                    next_scan += 1;
                }
                let scan_end = next_scan.saturating_add(REUSE_WINDOW).min(obls.len());
                let mut start = next_scan;
                let mut remaining = REUSE_EXTRA_CAP;
                while start < scan_end && remaining > 0 {
                    s.scan_step()?;
                    let group = obls[start].group_key(&low_rows);
                    let end = start
                        + obls[start..scan_end]
                            .partition_point(|o| o.group_key(&low_rows) == group);
                    let preserved = |d: u32| {
                        low_tax
                            .node(d as usize)
                            .classes
                            .first()
                            .is_some_and(|c| m.preserves(&loc, c.as_str()))
                    };
                    if preserved(group.2) {
                        for scan_idx in start..end {
                            s.scan_step()?;
                            if obl_settled[scan_idx] || batch_idxs.binary_search(&scan_idx).is_ok()
                            {
                                continue;
                            }
                            let eligible = match obls[scan_idx] {
                                Obl::Top(_) => true,
                                Obl::Sub(x, d) => {
                                    preserved(x) && !proofs.answers(x, d, &low_rows, &s)?
                                }
                                Obl::Ind(i, _) => m.preserves(&loc, individuals[i].as_str()),
                            };
                            if eligible {
                                scratch.push_vec(&mut combined, scan_idx, &s)?;
                                remaining -= 1;
                                if remaining == 0 {
                                    break;
                                }
                            }
                        }
                    }
                    start = end;
                }

                let mut attempts = tableau::BatchAttempts::new(&m.axioms, &s);
                let mut run_query_slice = |idxs: &[usize],
                                           retry: bool,
                                           shared_work: &mut usize|
                 -> Result<
                    Option<tableau::BatchResult<'_>>,
                    ScanStop,
                > {
                    if limits.dl_attempt_work.is_some() {
                        return Ok(None);
                    }
                    let mut buffers = Held::new(&meter);
                    let queries = Queries::group(&obls, idxs, &low_rows, &mut buffers, &s)?;
                    let bq = queries.as_batch();
                    let slice_cap = if idxs.len() > 1 {
                        PER_BATCH_WORK
                            .max(idxs.len().saturating_mul(250_000))
                            .min(128_000_000)
                    } else {
                        PER_SINGLETON_WORK
                    };
                    let mut slice = (*shared_work).min(slice_cap);
                    let before_slice = slice;
                    let r =
                        attempts.settle(&bq, &low_tax, &low_rows, &individuals, &mut slice, retry);
                    *shared_work = (*shared_work).saturating_sub(before_slice - slice);
                    match r {
                        Ok(r) => Ok(r),
                        Err(Error::Memory { .. }) => Ok(None),
                        Err(e) => Err(e.into()),
                    }
                };

                let has_extra = combined.len() > batch_idxs.len();
                let tab_res = match run_query_slice(&combined, has_extra, shared_work) {
                    Ok(r) => r,
                    Err(e) => {
                        m.free(&meter);
                        loc.free(&meter);
                        return Err(e);
                    }
                };
                if let Some(res) = tab_res {
                    total_tests += res.tests;
                    for u in res.proved_unsat {
                        proofs.insert(u, low_rows.bottom, &s)?;
                    }
                    proofs.record(res.proved.as_slice(), &low_tax, &s)?;
                    res.proved.transfer_batch(&mut proved_all, &s)?;
                    total_settled += apply(
                        &combined,
                        &mut obl_settled,
                        res.complete,
                        res.settled_class_pairs,
                        &proofs,
                    )?;
                    let before_len = batch_idxs.len();
                    retain(&mut batch_idxs, &s, |idx| Ok(!obl_settled[idx]))?;
                    if batch_idxs.is_empty() {
                        m.free(&meter);
                        continue;
                    }
                    if batch_idxs.len() < before_len {
                        // Partial progress shrunk the core batch; re-extract a smaller module
                        // for only the remaining unsettled obligations instead of repeating
                        // already-settled queries.
                        m.free(&meter);
                        s.push(&mut worklist, batch_idxs)?;
                        continue;
                    }
                }
                drop(combined);
                drop(scratch);
                if has_extra {
                    // Retry the core batch without opportunistically pulled obligations.
                    let retry = match run_query_slice(batch_idxs, false, shared_work) {
                        Ok(r) => r,
                        Err(e) => {
                            m.free(&meter);
                            loc.free(&meter);
                            return Err(e);
                        }
                    };
                    if let Some(res) = retry {
                        total_tests += res.tests;
                        for u in res.proved_unsat {
                            proofs.insert(u, low_rows.bottom, &s)?;
                        }
                        proofs.record(res.proved.as_slice(), &low_tax, &s)?;
                        res.proved.transfer_batch(&mut proved_all, &s)?;
                        total_settled += apply(
                            batch_idxs,
                            &mut obl_settled,
                            res.complete,
                            res.settled_class_pairs,
                            &proofs,
                        )?;
                        let before_len = batch_idxs.len();
                        retain(&mut batch_idxs, &s, |idx| Ok(!obl_settled[idx]))?;
                        if batch_idxs.is_empty() {
                            m.free(&meter);
                            continue;
                        }
                        if batch_idxs.len() < before_len {
                            m.free(&meter);
                            s.push(&mut worklist, batch_idxs)?;
                            continue;
                        }
                    }
                }
                if batch_idxs.len() > 1 {
                    m.free(&meter);
                    settlement::split(batch_idxs, &mut worklist, &s)?;
                    continue;
                }
                // Singleton fallback: Tier D on the star module.
                let idx = batch_idxs[0];
                let with = beside(&meter);
                let td = match component(session, &m.axioms, with, false, true, runs)? {
                    Some(ans) => Some(ans),
                    None => component(session, &m.axioms, with, false, false, runs)?,
                };
                m.free(&meter);
                let Some((td_sat, true, hierarchy, stats)) = td else {
                    loc.free(&meter);
                    return Ok(None);
                };
                let mut component_charge = Held::new(&meter);
                component_charge.grow(
                    stats
                        .memory
                        .saturating_sub(session.held.saturating_add(with))
                        .saturating_add(size_of::<Saturation>()),
                    &s,
                )?;
                match obls[idx] {
                    Obl::Top(d) => {
                        let d_cls = &low_tax.node(d as usize).classes[0];
                        if hierarchy.is_subclass(&Class::thing(), d_cls) {
                            push_proved(
                                &mut proved_all,
                                K::SubClassOf(thing(), C::Class(d_cls.clone())),
                            )?;
                        }
                    }
                    Obl::Sub(x, d) => {
                        let c_cls = &low_tax.node(x as usize).classes[0];
                        let d_cls = &low_tax.node(d as usize).classes[0];
                        if hierarchy.is_subclass(c_cls, d_cls) {
                            proofs.insert(x, d, &s)?;
                            push_proved(
                                &mut proved_all,
                                K::SubClassOf(C::Class(c_cls.clone()), C::Class(d_cls.clone())),
                            )?;
                        }
                    }
                    Obl::Ind(i, d) => {
                        let ind = individuals[i];
                        let d_cls = &low_tax.node(d as usize).classes[0];
                        component_charge.grow(td_sat.description_memory(), &s)?;
                        let mut found = false;
                        let mut stop = None;
                        let visited = td_sat.visit_realization(&mut |name, classes| {
                            if let Err(e) = s.scan_step() {
                                stop = Some(e);
                                return false;
                            }
                            if name == ind.as_str() {
                                for c in classes {
                                    if let Err(e) = s.scan_step() {
                                        stop = Some(e);
                                        return false;
                                    }
                                    if c == d_cls.as_str() {
                                        found = true;
                                        return false;
                                    }
                                }
                            }
                            true
                        });
                        if let Some(e) = stop {
                            return Err(e);
                        }
                        if visited != Some(Some(true)) && !found {
                            loc.free(&meter);
                            return Ok(None);
                        }
                        if found {
                            push_proved(
                                &mut proved_all,
                                K::ClassAssertion(
                                    C::Class(d_cls.clone()),
                                    Individual::Named(ind.clone()),
                                ),
                            )?;
                        }
                    }
                }
                obl_settled[idx] = true;
                total_settled += 1;
            }

            // Checkable `complete = true` invariant: every obligation must have been settled.
            if s.scan_any(&obl_settled, |&done| Ok(!done))? {
                loc.free(&meter);
                return Ok(None);
            }
            loc.free(&meter);
            *settled_count = total_settled;
            *tableau_tests = total_tests;
            sort(&mut proved_all, limits)?;
            let mut n = 0;
            let mut after_heap = 0usize;
            for i in 0..proved_all.len() {
                s.scan_step()?;
                if n == 0 || proved_all[n - 1] != proved_all[i] {
                    after_heap = after_heap
                        .saturating_add(dl_reduce::axiom_retained_heap_bytes(&proved_all[i]));
                    proved_all.swap(n, i);
                    n += 1;
                }
            }
            proved_all.truncate(n);
            Ok(Some(Rows::proved(proved_all, after_heap)))
        };
        settlement::with_rows(&meter, || {
            ScanStop::finish(with_work(
                &effort.batch_work,
                tableau::BATCH_WORK,
                run_batches,
            ))
            .map(Option::flatten)
        })
    };

    if let Some(plan) = &private {
        if !guardable || roles.is_none() {
            return Ok(None);
        }
        retire_lower(saved_low.take(), limits);
        split_round(&mut cap, &mut effort.runs)?;
        if cap.broken || cap.count == 0 || cap.apart() {
            return Ok(None);
        }
        // Both settlement routes read the original rows, including D.
        // A small terminology module can settle a class question even
        // when the batch would need to index the entire original ABox.
        let proofs = if cap.has_open() {
            let mut proved = None;
            let (unsat, open_classes, _, _) = cap.open_work();
            if plain_roles
                && unsat.saturating_add(open_classes) <= SMALL_OPEN
                && prefer_early_terminology(
                    rows.len(),
                    individuals.len(),
                    individual_free_terminology,
                )
            {
                let open = cap.open(&low_tax, &low_rows, &s)?;
                proved = settle(
                    &open,
                    &cap,
                    false,
                    &mut effort.runs,
                    &mut effort.settled,
                    &mut effort.tableau,
                )?;
                meter.free(vec_bytes(&open));
            }
            if let Some(rows) = proved {
                rows
            } else {
                effort.settled = 0;
                effort.tableau = 0;
                let Some(rows) = settle_batched(
                    &cap,
                    &mut effort.runs,
                    &mut effort.settled,
                    &mut effort.tableau,
                )?
                else {
                    return Ok(None);
                };
                rows
            }
        } else {
            Rows::default()
        };
        let Some(names) = publish::restore(&individuals, &plan.subjects, &mut low_types, &s)?
        else {
            return Ok(None);
        };
        let answer = publish::Settlement {
            low: &low_tax,
            names: &names,
            types: &low_types,
            proved: &proofs.axioms,
        }
        .publish(sat, roles.take(), rows, session, retained, start, &s)?;
        if answer.is_some() {
            effort.split = cap.split;
        }
        return Ok(answer);
    }

    // Prefer guarding all existentials, then just functional ones, then
    // keep every restriction intact while still choosing by profile.
    let assigned_guard = |cap: &mut Cap, runs: &mut usize| -> Result<bool, Error> {
        Ok(guard(2, true, cap, runs)?
            || (!cap.broken && guard(1, true, cap, runs)?)
            || (!cap.broken && guard(0, true, cap, runs)?))
    };
    // The rounds of guarded bounds, each made once: while no bound is consistent or
    // the bounds leave the types of an individual apart, and once more for the classes
    // that a module does not settle.
    let rounds = if neg_univ_heavy {
        [(2u8, true), (1u8, true), (0u8, false)]
    } else if large_ontology {
        [(1u8, true), (2u8, true), (0u8, false)]
    } else {
        [(0u8, false), (2u8, false), (2u8, true)]
    };
    let mut round = 0;
    let mut split_pending =
        !assigned_only && guardable && (cap.count == 0 || cap.apart() || cap.has_open());
    // A counted batch that reaches a large assertion graph can split into
    // singleton queries that each rebuild the same graph. With few choices,
    // let the first assigned round avoid its extra types before handing off.
    // If all types agree, settlement can omit the assertions altogether.
    let guard_first = guard_universals
        || split_pending
            && allow_tableau
            && counted_pair
            && !neg_univ_heavy
            && plain_roles
            && individual_free_terminology
            && triggers.len() <= 64
            && object_assertions > COUNTED_BATCH_CAP;
    if guard_first {
        let (mode, assign) = rounds[0];
        guard(mode, assign, &mut cap, &mut effort.runs)?;
        if cap.broken {
            return Ok(None);
        }
        round = 1;
    }
    let mut may_hand_off = large_ontology;
    let mut generators = Rows::default();
    let mut last_batched_work: Option<(usize, usize, usize, usize)> = None;
    let mut tried_wide_terminology = false;
    loop {
        // Early handoff on large ontologies: once consistency is proved (`cap.count > 0`)
        // and the remaining open obligations are already small, settle them directly via
        // batched signature-preserving star modules instead of spending global guarded rounds.
        if large_ontology && cap.count > 0 && (!split_pending || (guard_first && !cap.apart())) {
            let cur_work = cap.open_work();
            let (unsat_cnt, open_classes, class_pairs, ind_pairs) = cur_work;
            if unsat_cnt == 0 && class_pairs == 0 && ind_pairs == 0 {
                break;
            }
            if medium_plain
                && !tried_wide_terminology
                && !cap.apart()
                && small_guard_remainder(true, cur_work)
            {
                let open = cap.open(&low_tax, &low_rows, &s)?;
                if !open.is_empty() && open.len() <= 1024 {
                    tried_wide_terminology = true;
                    if s.spend_and_poll(rows.len().saturating_mul(2))? {
                        let result = settle(
                            &open,
                            &cap,
                            false,
                            &mut effort.runs,
                            &mut effort.settled,
                            &mut effort.tableau,
                        );
                        match result {
                            Ok(Some(rows)) => {
                                meter.free(vec_bytes(&open));
                                generators = rows;
                                break;
                            }
                            Ok(None) | Err(Error::Memory { .. }) => {
                                effort.settled = 0;
                                effort.tableau = 0;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                }
                meter.free(vec_bytes(&open));
            }
            if last_batched_work != Some(cur_work)
                && !cap.apart()
                && plain_roles
                && prefer_early_terminology(
                    rows.len(),
                    individuals.len(),
                    individual_free_terminology,
                )
                && unsat_cnt.saturating_add(open_classes) <= SMALL_OPEN
            {
                let open = cap.open(&low_tax, &low_rows, &s)?;
                if !open.is_empty() && open.len() <= SMALL_OPEN {
                    if let Some(rows) = settle(
                        &open,
                        &cap,
                        false,
                        &mut effort.runs,
                        &mut effort.settled,
                        &mut effort.tableau,
                    )? {
                        meter.free(vec_bytes(&open));
                        generators = rows;
                        break;
                    }
                    effort.settled = 0;
                    effort.tableau = 0;
                }
                meter.free(vec_bytes(&open));
            }
            if last_batched_work != Some(cur_work)
                && unsat_cnt <= SETTLES_UNSAT
                && class_pairs.saturating_add(ind_pairs) <= SETTLES_PAIRS
            {
                last_batched_work = Some(cur_work);
                if let Some(rows) = settle_batched(
                    &cap,
                    &mut effort.runs,
                    &mut effort.settled,
                    &mut effort.tableau,
                )? {
                    generators = rows;
                    break;
                }
                effort.settled = 0;
                effort.tableau = 0;
            }
        }
        // Keep the split bounds available if the assigned round or the
        // class-only settlement declined.
        if split_pending {
            split_pending = false;
            split_round(&mut cap, &mut effort.runs)?;
            if cap.broken {
                return Ok(None);
            }
            effort.split = cap.split;
            continue;
        }
        while round < rounds.len() && guardable && (cap.count == 0 || cap.apart()) {
            let (elect_mode, assign) = rounds[round];
            round += 1;
            let before_work = cap.open_work();
            let had_consistent = cap.count > 0;
            early.set(may_hand_off);
            let ran = if elect_mode == 2 && assign {
                assigned_guard(&mut cap, &mut effort.runs)
            } else {
                guard(elect_mode, assign, &mut cap, &mut effort.runs)
            };
            early.set(false);
            ran?;
            if cap.broken {
                return Ok(None);
            }
            if large_ontology && cap.count > 0 {
                let after_work = cap.open_work();
                let shrunk = !had_consistent
                    || after_work.0 < before_work.0
                    || after_work.1 < before_work.1
                    || after_work.2 < before_work.2
                    || after_work.3 < before_work.3;
                // Stop repeating global guarded rounds once a round fails to shrink the
                // candidate set or reduces open work to a small residual for module settlement.
                if (after_work.0 <= SETTLES_UNSAT
                    && after_work.2.saturating_add(after_work.3) <= SETTLES_PAIRS)
                    || (had_consistent && !shrunk)
                {
                    break;
                }
            }
        }
        if large_ontology && cap.count > 0 && cap.apart() {
            let cur_work = cap.open_work();
            if last_batched_work != Some(cur_work) {
                last_batched_work = Some(cur_work);
                if let Some(rows) = settle_batched(
                    &cap,
                    &mut effort.runs,
                    &mut effort.settled,
                    &mut effort.tableau,
                )? {
                    generators = rows;
                    break;
                }
                effort.settled = 0;
                effort.tableau = 0;
            }
            if let Some(state) = handed.take() {
                // the settlement left a type or a row open, so the round that stopped
                // early for it goes on from its picks
                resume.set(Some(state));
                may_hand_off = false;
                round -= 1;
                continue;
            }
            if guardable {
                let added = guard(0, true, &mut cap, &mut effort.runs)?;
                if cap.broken {
                    return Ok(None);
                }
                if added && (!cap.apart() || cap.open_work() != cur_work) {
                    continue;
                }
            }
        }
        if cap.count == 0 || cap.apart() {
            // When Horn upper bounds leave consistency or individual types unsettled, try
            // settling the full logical ontology directly via the SROIQ(D) tableau if small.
            let mut logical_rows: Vec<&K> = Vec::new();
            let mut non_decl_count = 0usize;
            for (i, &ax) in rows.iter().enumerate() {
                if i.is_multiple_of(RANGE_POLL_STEP) {
                    poll(limits)?;
                }
                if logical(ax) && !eliminated_datatypes.contains(&i) {
                    if !matches!(ax, K::Declaration(_)) {
                        non_decl_count += 1;
                    }
                    s.push(&mut logical_rows, ax)?;
                }
            }
            let full_ans = if non_decl_count <= FULL_TABLEAU_CAP {
                let par = ParallelAdmit::new(session, retained);
                let res = with_work(&effort.tableau_work, tableau::WORK, |work| {
                    tableau::settle_full_par(
                        &logical_rows,
                        &low_tax,
                        &low_rows,
                        &individuals,
                        &low_types,
                        (cap.count > 0).then_some(cap.extras.as_slice()),
                        cap.extra_types.as_deref(),
                        work,
                        (par.threads > 1).then_some(&par),
                        &s,
                    )
                });
                par.sync_peak(session);
                match res {
                    Ok(ans) => ans,
                    Err(Error::Memory { .. }) => None,
                    Err(e) => {
                        meter.free(vec_bytes(&logical_rows));
                        return Err(e);
                    }
                }
            } else {
                None
            };
            meter.free(vec_bytes(&logical_rows));
            drop(logical_rows);
            match full_ans {
                Some(tableau::FullAnswer::Inconsistent(tests)) => {
                    effort.tableau = tests;
                    effort.guarded = cap.guarded;
                    cap.free(&meter);
                    retire_lower(saved_low, limits);
                    meter.free(
                        low_tax
                            .estimated_bytes()
                            .saturating_add(closure_bytes(&low_rows))
                            .saturating_add(vec_bytes(&low_types)),
                    );
                    drop((cap, low_tax, low_rows, low_types));
                    let unsat_ax = [K::SubClassOf(thing(), nothing())];
                    let Some((answer, false, tax, stats, with)) =
                        run(&lower, &unsat_ax, true, &mut effort.runs)?
                    else {
                        return Ok(None);
                    };
                    return finish(sat, answer, false, tax, stats, with);
                }
                Some(tableau::FullAnswer::Consistent(mut proved, tests)) => {
                    effort.tableau = tests;
                    let before_heap = heap(&proved);
                    sort(&mut proved, limits)?;
                    proved.dedup();
                    let after_heap = heap(&proved);
                    meter.free(before_heap.saturating_sub(after_heap));
                    generators = Rows::proved(proved, after_heap);
                    break;
                }
                None => {
                    let cur_work = cap.open_work();
                    if cap.count > 0
                        && last_batched_work != Some(cur_work)
                        && let Some(rows) = settle_batched(
                            &cap,
                            &mut effort.runs,
                            &mut effort.settled,
                            &mut effort.tableau,
                        )?
                    {
                        generators = rows;
                        break;
                    }
                    effort.settled = 0;
                    effort.tableau = 0;
                    return Ok(None);
                }
            }
        }
        let open = cap.open(&low_tax, &low_rows, &s)?;
        if open.is_empty() {
            meter.free(vec_bytes(&open));
            break;
        }
        // A few choices can leave hundreds of classes open. Try assigning
        // those choices by profile before the wide tableau pass. With many
        // triggers, the guarded runs can cost more than the entire batch.
        if large_ontology
            && open.len() > 256
            && guardable
            && round < rounds.len()
            && triggers.len() <= 64
        {
            meter.free(vec_bytes(&open));
            drop(open);
            round = rounds.len();
            assigned_guard(&mut cap, &mut effort.runs)?;
            if cap.broken {
                return Ok(None);
            }
            continue;
        }
        // First try the existing terminology / single-module settlement when small, then
        // batched signature-preserving star/bottom modules on large ontologies or after
        // guarded rounds are exhausted.
        if (!large_ontology || open.len() <= SMALL_OPEN)
            && let Some(rows) = settle(
                &open,
                &cap,
                round >= rounds.len(),
                &mut effort.runs,
                &mut effort.settled,
                &mut effort.tableau,
            )?
        {
            meter.free(vec_bytes(&open));
            generators = rows;
            break;
        }
        effort.settled = 0;
        effort.tableau = 0;
        // On large ontologies with plain roles and many open classes, try the single
        // individual-free terminology bottom module (`O \ A`) BEFORE batched star modules:
        // consistency and individual types are already settled here, so when the terminology
        // module mentions no individual, one ABox-free tableau pass settles every open class
        // without paying star-module ABox overhead.
        if large_ontology && open.len() > SMALL_OPEN && plain_roles && !tried_wide_terminology {
            tried_wide_terminology = true;
            if s.spend_and_poll(rows.len().saturating_mul(2))? {
                let result = settle(
                    &open,
                    &cap,
                    false,
                    &mut effort.runs,
                    &mut effort.settled,
                    &mut effort.tableau,
                );
                match result {
                    Ok(Some(rows)) => {
                        meter.free(vec_bytes(&open));
                        generators = rows;
                        break;
                    }
                    Ok(None) | Err(Error::Memory { .. }) => {
                        effort.settled = 0;
                        effort.tableau = 0;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        if large_ontology || round >= rounds.len() {
            let cur_work = cap.open_work();
            if last_batched_work != Some(cur_work) {
                last_batched_work = Some(cur_work);
                if let Some(rows) = settle_batched(
                    &cap,
                    &mut effort.runs,
                    &mut effort.settled,
                    &mut effort.tableau,
                )? {
                    meter.free(vec_bytes(&open));
                    generators = rows;
                    break;
                }
            }
        }
        effort.settled = 0;
        effort.tableau = 0;
        let before = open.len();
        meter.free(vec_bytes(&open));
        drop(open);
        // the round that assigns its picks can still close rows that the module did not
        if !guardable || round >= rounds.len() {
            return Ok(None);
        }
        round = rounds.len();
        let added = assigned_guard(&mut cap, &mut effort.runs)?;
        let Some(has_counted_gap) = counted_gap(&s)? else {
            return Ok(None);
        };
        if !added || cap.broken {
            if !cap.broken && cap.count > 0 && has_counted_gap && plain_roles {
                let cur_work = cap.open_work();
                if last_batched_work != Some(cur_work)
                    && let Some(rows) = settle_batched(
                        &cap,
                        &mut effort.runs,
                        &mut effort.settled,
                        &mut effort.tableau,
                    )?
                {
                    generators = rows;
                    break;
                }
            }
            return Ok(None);
        }
        let after = cap.open(&low_tax, &low_rows, &s)?;
        let shrunk = after.len() < before;
        meter.free(vec_bytes(&after));
        drop(after);
        if !shrunk {
            if cap.count > 0 && has_counted_gap && plain_roles {
                let cur_work = cap.open_work();
                if last_batched_work != Some(cur_work)
                    && let Some(rows) = settle_batched(
                        &cap,
                        &mut effort.runs,
                        &mut effort.settled,
                        &mut effort.tableau,
                    )?
                {
                    generators = rows;
                    break;
                }
            }
            return Ok(None);
        }
    }
    effort.guarded = cap.guarded;
    // Only a completed, unrestricted ledger reaches this point. A
    // partial batch cannot leave its worklist until all obligations, including
    // type and bottom questions, have been decided. Do not use partial
    // answers or any proof suppressed by a projection mask here.
    if !cap.broken
        && cap.count > 0
        && cap.extra_types.is_some()
        && (!generators.axioms.is_empty() || saved_low.is_none())
        && let Some(answer) = (publish::Settlement {
            low: &low_tax,
            names: &individuals,
            types: &low_types,
            proved: &generators.axioms,
        })
        .publish(sat, roles.take(), rows, session, retained, start, &s)?
    {
        return Ok(Some(answer));
    }
    drop(roles);
    cap.free(&meter);
    meter.free(
        low_tax
            .estimated_bytes()
            .saturating_add(closure_bytes(&low_rows))
            .saturating_add(vec_bytes(&low_types)),
    );
    if probes.is_some() && core.is_some() && generators.axioms.is_empty() && individuals.is_empty()
    {
        // The caller reads only the taxonomy. Rebuilding the last lower
        // saturation would reproduce this exact taxonomy.
        let stats = Stats {
            memory: session.held.saturating_add(low_tax.estimated_bytes()),
            taxonomy_memory: low_tax.estimated_bytes(),
            peak_memory: session.peak.get(),
            index: start.elapsed(),
            ..Stats::default()
        };
        return Ok(Some((true, low_tax, stats)));
    }
    if generators.axioms.is_empty()
        && let Some((answer, stats, with)) = saved_low.take()
    {
        drop((cap, low_rows, low_types));
        return finish(sat, answer, true, low_tax, stats, with);
    }
    retire_lower(saved_low, limits);
    drop((cap, low_tax, low_rows, low_types));

    let Some((answer, true, tax, stats, with)) =
        run(&lower, &generators.axioms, true, &mut effort.runs)?
    else {
        return Ok(None);
    };
    finish(sat, answer, true, tax, stats, with)
}

/// Whether `k` is a simple named-class inclusion already entailed by the current lower
/// bound's taxonomy and transitive closure.
fn already_entailed_by_low(k: &K, tax: &Taxonomy, rows: &Closure) -> bool {
    let K::SubClassOf(sub, sup) = k else {
        return false;
    };
    if matches!(sup, C::Class(c) if c.as_str() == crate::vocab::OWL_THING)
        || matches!(sub, C::Class(c) if c.as_str() == crate::vocab::OWL_NOTHING)
    {
        return true;
    }
    let C::Class(a) = sub else {
        return false;
    };
    let Some(na) = tax.node_of(a) else {
        return false;
    };
    if na == rows.bottom as usize {
        return true;
    }
    let C::Class(b) = sup else {
        return false;
    };
    let Some(nb) = tax.node_of(b) else {
        return false;
    };
    rows.has(na as u32, nb as u32)
}

pub(super) mod aliases;
pub(super) mod complement;
mod covered;
pub(super) mod horn_delta;
pub(super) mod observed_targets;
mod plain_pair;

/// A named conjunctive alternative can close this union in two Horn runs.
/// Keep its name available until the occurrence check has run.
pub(super) fn covered_candidate(ax: &K) -> bool {
    covered::candidate(ax)
}

mod bottom;
pub(super) mod finite;
mod guarded;
mod inactive;
pub(super) mod private_abox;
mod publish;
mod settlement;
#[cfg(test)]
mod settlement_probe;
mod split;
mod tableau;
#[cfg(test)]
mod tests;
