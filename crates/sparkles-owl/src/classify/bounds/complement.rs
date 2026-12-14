//! Exact Horn reduction for ontologies whose only non-Horn axioms are pure complement
//! definitions `D_i ≡ ¬E_i` beside a Horn, individual-free, nominal-free, datatype-free
//! core `O_core`.
//!
//! Suppose `O = O_core ∪ {D_i ≡ ¬E_i : 1 ≤ i ≤ m}`, where:
//! - every `D_i` is a distinct named class (`∉ {owl:Thing, owl:Nothing}`) that occurs in no
//!   other logical axiom of `O` (declarations aside),
//! - every `E_i` mentions no `D_j`, no individuals, no nominals, no datatypes/data
//!   properties, and `P_i ≡ E_i` is Horn for a fresh proxy `P_i`,
//! - every logical axiom of `O_core` is Horn and mentions no individuals, no nominals,
//!   no datatypes/data properties, and no `owl:topObjectProperty`.
//!
//! To avoid quadratic existential feedback loops (`P_j ⊑ P_i ⊑ E_i`) and to keep clash
//! tests free of negative existential automata, Phase 1 uses separate one-way proxies:
//! `O_1 = O_core ∪ {P_i^+ ⊑ E_i, E_i ⊑ P_i^- : 1 ≤ i ≤ m}`. Every model `I` of `O_core`
//! extends uniquely to `O_1` via `(P_i^+)^I = (P_i^-)^I = E_i^I` and to `O` via
//! `D_i^I = Δ^I \ E_i^I`, so:
//! - `O` is consistent iff `O_1` is consistent,
//! - `O_core ⊨ E_j ⊑ E_i` iff `O_1 ⊨ P_j^+ ⊑ P_i^-`,
//! - `O_core ⊨ E_i ⊑ ⊥` iff `O_1 ⊨ P_i^+ ⊑ ⊥`, and `O_core ⊨ ⊤ ⊑ E_i` iff `O_1 ⊨ ⊤ ⊑ P_i^-`.
//!
//! When `O_1` is consistent, every named class subsumption of `O` falls into four exact cases:
//! 1. Core vs core (`A, B ∈ C_core`): `O ⊨ A ⊑ B ⇔ O_1 ⊨ A ⊑ B`.
//! 2. Defined vs defined (`D_i, D_j`): `O ⊨ D_i ⊑ D_j ⇔ O_1 ⊨ P_j^+ ⊑ P_i^-` (with
//!    `O_1 ⊨ ⊤ ⊑ P_i^- ⇔ O ⊨ D_i ⊑ ⊥` and `O_1 ⊨ P_i^+ ⊑ ⊥ ⇔ O ⊨ ⊤ ⊑ D_i`).
//! 3. Defined vs core (`D_i ⊑ A`): `O ⊨ D_i ⊑ A ⇔ O_core ⊨ ⊤ ⊑ A ⊔ E_i`. Because `O_1` is
//!    datatype-free Horn (closed under direct products of models), `O_core ⊨ ⊤ ⊑ A ⊔ E_i`
//!    holds iff `O_1 ⊨ ⊤ ⊑ A` or `O_1 ⊨ ⊤ ⊑ P_i^-`.
//! 4. Core vs defined (`A ⊑ D_i`): `O ⊨ A ⊑ D_i ⇔ O_core ∪ {P_i^+ ⊑ E_i} ⊨ A ⊓ P_i^+ ⊑ ⊥`.
//!    Notice the negative proxies `E_i ⊑ P_i^-` are dropped entirely during Phase 3 clash
//!    testing, eliminating all proxy automata. Direct `DisjointClasses(U, V)` axioms cover
//!    all maximal proxy groups under `V` via `U ⊑ D_{g_max}`, and any remaining pair is
//!    settled by bottom-up consistent leaf-bucket group tests (`T ⊑ BA_a ⊓ BP_p`).

use super::super::horn::HornIx;
use super::super::index::{BOTTOM, Ex, Node, Role, RoleName, TOP};
use super::super::saturate::{self, Concl, Contexts, Dynamic, Stop};
use super::*;
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_ontology::SubObjectPropertyExpression;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// Prefixes for internal proxy, sentinel, and test classes during pure-complement reduction.
const POS_PROXY_PREFIX: &str = "urn:sparkles:bounds:cpp";
const NEG_PROXY_PREFIX: &str = "urn:sparkles:bounds:cpn";
const SENTINEL_PREFIX: &str = "urn:sparkles:bounds:cps";
const BUCKET_A_PREFIX: &str = "urn:sparkles:bounds:cba";
const BUCKET_P_PREFIX: &str = "urn:sparkles:bounds:cbp";
pub(in crate::classify) const TEST_PREFIX: &str = "urn:sparkles:bounds:ct";

/// Maximum number of group-testing Horn rounds before declining to ordinary bounds.
const MAX_GROUP_ROUNDS: usize = 128;
/// Maximum number of simultaneous group tests per Horn batch when rebuilding axioms.
const MAX_BATCH_TESTS: usize = 2048;
/// Maximum number of simultaneous group tests when reusing the clean `O_core` Horn index.
const CORE_BATCH_TESTS: usize = 16_384;

#[cfg(test)]
thread_local! {
    /// Forces `prune_by_clash` to hit `ROW_WORK` on its first work spend, testing that
    /// work exhaustion cleanly declines complement classification instead of certifying
    /// an incomplete taxonomy.
    pub(super) static TEST_EXHAUST_PRUNE_WORK: Cell<bool> = const { Cell::new(false) };
}

type HornRun<'m> = (Live<'m>, bool, Taxonomy, Held<'m>, Stats, usize);
/// Release the completed saturation while retaining the taxonomy's admission
/// until the inverse witness sweep finishes consuming its rows.
pub(super) fn sweep_taxonomy(run: HornRun<'_>) -> Option<(Taxonomy, Held<'_>)> {
    let (_live, consistent, tax, held, _, _) = run;
    consistent.then_some((tax, held))
}

type PreorderData<'m> = (Vec<bool>, Vec<Vec<usize>>, Held<'m>);
type Buckets<'m> = (Vec<Vec<usize>>, Held<'m>);
type FastPhase1<'m> = (
    Taxonomy,
    Held<'m>,
    Vec<bool>,
    Vec<Vec<usize>>,
    Held<'m>,
    Vec<Vec<u32>>,
    Held<'m>,
);

fn core_role_of(sat: &Saturation, prop: &ObjectPropertyExpression) -> Option<Role> {
    let roles = &sat.index.as_ref()?.roles;
    match prop {
        ObjectPropertyExpression::Property(p) => sat.interner.role_id(&RoleName::Object(p.clone())),
        ObjectPropertyExpression::InverseOf(p) => sat
            .interner
            .role_id(&RoleName::Inverse(p.clone()))
            .or_else(|| {
                let r = sat.interner.role_id(&RoleName::Object(p.clone()))?;
                roles.inv(r)
            }),
    }
}

fn core_class_ex(sat: &Saturation, cls: &Class) -> Option<Ex> {
    if cls.as_str() == crate::vocab::OWL_THING {
        Some(TOP)
    } else if cls.as_str() == crate::vocab::OWL_NOTHING {
        Some(BOTTOM)
    } else {
        sat.interner.class_ex(cls)
    }
}

fn core_sat_eligible(sat: &Saturation) -> bool {
    let Some(ix) = sat.index.as_ref() else {
        return false;
    };
    ix.horn.is_some()
        && saturate::plain(ix)
        && ix.dl.is_none()
        && ix.dt.is_none()
        && ix.top_chain.is_none()
        && ix.universal.is_empty()
        && ix.horn.as_ref().is_none_or(|h| h.defer.is_none())
}

/// Borrow the two sides of each clash test. With a shared inverse role,
/// the filler conjunction is the root and the class bucket is its target.
type Clash<'a> = (&'a [usize], &'a [usize]);

struct CoreIndex<'m> {
    live: Live<'m>,
    classes: Vec<Option<Ex>>,
    proxies: Vec<(Role, Ex)>,
    _held: Held<'m>,
}

struct QueryBudget<'a, 'm> {
    held: &'a mut Held<'m>,
    s: &'a Scratch<'m>,
    error: Option<Error>,
}
impl saturate::DynamicBudget for QueryBudget<'_, '_> {
    fn admit(&mut self, bytes: usize) -> bool {
        self.error = self.held.grow(bytes, self.s).err();
        self.error.is_none()
    }
    fn credit(&mut self, bytes: usize) {
        self.held.bytes -= bytes;
        self.held.meter.free(bytes);
    }
    fn on_overflow(&mut self) {}
}

impl QueryBudget<'_, '_> {
    fn intern(
        &mut self,
        dynamic: &Dynamic,
        core: &[Ex],
        unique: bool,
    ) -> Result<Option<Ex>, Error> {
        let id = if unique {
            dynamic.alloc_unique_with_budget(core, self)
        } else {
            match core {
                [] => Some(TOP),
                [only] => Some(*only),
                _ => dynamic.intern_with_budget(core, self),
            }
        };
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        Ok(id)
    }
}

impl<'m> CoreIndex<'m> {
    /// Saturate only TOP and the requested roots. A root with link seeds
    /// must be unique, even if another test uses the same named classes.
    fn run_core_queries<'q>(
        &self,
        queries: impl ExactSizeIterator<Item = Clash<'q>>,
        inverse: Option<&ObjectPropertyExpression>,
        session: &Session<'_>,
        retained: usize,
        s: &Scratch<'m>,
        runs: &mut usize,
    ) -> Result<Option<(Vec<bool>, Held<'m>)>, Error> {
        let sat = &self.live.sat;
        let ix = sat.index.as_ref().unwrap();
        let hi = ix.horn.as_deref().unwrap();
        let limits = session.limits;
        let mut scan = TerminologyScan { limits, steps: 0 };
        let mut held = Held::new(s.meter);
        let mut output = Held::new(s.meter);
        let mut flags = Vec::new();
        output.reserve_vec(&mut flags, queries.len(), s)?;
        let n_static = ix.head_len();
        held.grow(Dynamic::empty_bytes(), s)?;
        let dynamic = Dynamic::new(n_static as Ex);
        let mut ctx = Contexts::new();
        held.reserve_vec(&mut ctx, n_static, s)?;
        for _ in 0..n_static {
            scan.step()?;
            ctx.push(OnceLock::new());
        }
        let mut roots = Vec::new();
        let mut seeds = Vec::new();
        let mut test_ids = Vec::new();
        held.reserve_vec(&mut roots, queries.len() + 1, s)?;
        held.reserve_vec(&mut test_ids, queries.len(), s)?;
        roots.push(TOP);
        let mut seed_count = 0usize;
        let mut items = 0usize;
        let mut temporary = Held::new(s.meter);
        let mut core = Vec::new();
        let mut links = Vec::new();
        let mut target = Vec::new();
        let mut stack = Vec::new();
        let mut targets = FxHashMap::default();
        for (ab, pb) in queries {
            scan.step()?;
            items = items.saturating_add(ab.len()).saturating_add(pb.len());
            core.clear();
            links.clear();
            let reverse = if let Some(prop) = inverse {
                let Some(r) = core_role_of(sat, prop) else {
                    return Ok(None);
                };
                for &g in pb {
                    scan.step()?;
                    temporary.push_vec(&mut core, self.proxies[g].1, s)?;
                }
                Some(r)
            } else {
                for &a in ab {
                    scan.step()?;
                    let Some(e) = self.classes[a] else {
                        return Ok(None);
                    };
                    temporary.push_vec(&mut core, e, s)?;
                }
                None
            };
            let fill = reverse.iter().map(|&r| (r, ab, None)).chain(
                pb.iter()
                    .take(if reverse.is_some() { 0 } else { pb.len() })
                    .map(|&g| {
                        let (r, f) = self.proxies[g];
                        (r, &[][..], Some(f))
                    }),
            );
            for (r, fillers, one) in fill {
                scan.step()?;
                for role in std::iter::once(r)
                    .chain(ix.roles.sup.get(r as usize).into_iter().flatten().copied())
                {
                    scan.step()?;
                    if hi.dead.binary_search(&role).is_ok()
                        || ix
                            .roles
                            .inv(role)
                            .is_some_and(|inv| hi.dead.binary_search(&inv).is_ok())
                    {
                        return Ok(None);
                    }
                }
                let key = (r, fillers, one);
                let to = if let Some(&id) = targets.get(&key) {
                    id
                } else {
                    target.clear();
                    for &a in fillers {
                        scan.step()?;
                        let Some(e) = self.classes[a] else {
                            return Ok(None);
                        };
                        temporary.push_vec(&mut target, e, s)?;
                    }
                    if let Some(f) = one {
                        temporary.push_vec(&mut target, f, s)?;
                    }
                    if let Some(&Some(range)) = ix.roles.range.get(r as usize) {
                        temporary.push_vec(&mut stack, range, s)?;
                    }
                    while let Some(x) = stack.pop() {
                        scan.step()?;
                        match ix.head(x).node {
                            Node::Conj(a, b) => {
                                temporary.push_vec(&mut stack, a, s)?;
                                temporary.push_vec(&mut stack, b, s)?;
                            }
                            Node::Top => (),
                            _ => temporary.push_vec(&mut target, x, s)?,
                        }
                    }
                    scan.sort_unique(&mut target)?;
                    if target.first() == Some(&TOP) {
                        target.remove(0);
                    }
                    let mut budget = QueryBudget {
                        held: &mut held,
                        s,
                        error: None,
                    };
                    let Some(id) = budget.intern(&dynamic, &target, false)? else {
                        return Ok(None);
                    };
                    *temporary.map_entry(&mut targets, key, s)? = id;
                    id
                };
                temporary.push_vec(&mut links, (r, to), s)?;
            }
            scan.sort_unique(&mut core)?;
            if core.first() == Some(&TOP) {
                core.remove(0);
            }
            scan.sort_unique(&mut links)?;
            let mut budget = QueryBudget {
                held: &mut held,
                s,
                error: None,
            };
            let Some(tid) = budget.intern(&dynamic, &core, !links.is_empty())? else {
                return Ok(None);
            };
            if links.is_empty() {
                roots.push(tid);
            } else {
                let ctx = dynamic.ctx(tid);
                ctx.st.lock().r3.mark_seeded();
                let mut todo = ctx.todo.lock();
                held.reserve_vec(&mut todo, links.len(), s)?;
                for &(r, to) in &links {
                    scan.step()?;
                    todo.push(Concl::Succ(r, to));
                }
                seed_count += links.len();
                held.push_vec(&mut seeds, tid, s)?;
            }
            test_ids.push(tid);
        }
        drop((core, links, target, stack, targets, temporary));
        scan.sort_unique(&mut roots)?;
        // Transfer waiting messages to the saturation ledger. Any spare
        // capacity stays on the scratch meter for the duration of the run.
        let base_memory = retained
            .saturating_add(s.meter.mark())
            .saturating_sub(seed_count * size_of::<Concl>());
        let paid_before = session.admitted.load(Ordering::Relaxed);
        let threads = if roots.len() + seeds.len() <= 16 && items <= 256 {
            1
        } else if limits.threads == 0 {
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
        } else {
            limits.threads
        };
        let max_memory = limits
            .max_memory
            .into_iter()
            .chain(limits.horn_memory)
            .min();
        if max_memory.is_some_and(|m| retained.saturating_add(s.meter.mark()) > m) {
            return Ok(None);
        }
        let bounds = saturate::Bounds {
            threads,
            deadline: limits.deadline,
            max_memory,
            cancelled: limits
                .cancelled
                .as_deref()
                .map(|f| f as &(dyn Fn() -> bool + Sync)),
            charge: limits
                .charge
                .as_deref()
                .map(|f| f as &(dyn Fn(usize) -> bool + Sync)),
            base_memory,
            base_queued: seed_count,
            paid_memory: paid_before,
            peak_memory: session.peak.get(),
            dynamic: Some(&dynamic),
            dl: None,
            steps: false,
            partial: false,
        };
        *runs += 1;
        let _trace = saturate::trace_scope("complement_query");
        let (totals, stop) =
            saturate::saturate_counted_tracked(ix, &ctx, &roots, &seeds, &[], &bounds, None, None);
        session.admitted.fetch_max(totals.paid, Ordering::Relaxed);
        session.peak.set(session.peak.get().max(totals.peak));
        match stop {
            None => (),
            Some(Stop::Cancelled) => return Err(Error::Cancelled),
            Some(Stop::Timeout) => return Err(Error::Timeout),
            Some(_) => return Ok(None),
        }
        for tid in test_ids {
            scan.step()?;
            let c = if (tid as usize) < n_static {
                ctx[tid as usize].get().map(Box::as_ref)
            } else {
                dynamic.get_ctx(tid)
            };
            let Some(c) = c else {
                return Ok(None);
            };
            let st = c.st.lock();
            if !st.init {
                return Ok(None);
            }
            flags.push(st.bottom);
        }
        Ok(Some((flags, output)))
    }
}

struct Detected<'a, 'm> {
    core: Vec<&'a K>,
    defs: Vec<(&'a Class, &'a C)>,
    disjoint_sets: Vec<Vec<&'a Class>>,
    has_negatives: bool,
    _held: Held<'m>,
}

/// Partition one complete batch. A missing test row invalidates the proof.
pub(super) fn absorb_tested_buckets(
    to_test: Buckets<'_>,
    test_classes: &[Class],
    b_tax: &Taxonomy,
    (consistent_buckets, out_held): (&mut Vec<Vec<usize>>, &mut Held<'_>),
    (pending, pending_held): (&mut Vec<Vec<usize>>, &mut Held<'_>),
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let Some(bottom) = b_tax.node_of_iri(crate::vocab::OWL_NOTHING) else {
        return Ok(false);
    };
    absorb_results(
        to_test,
        |i| Some(b_tax.node_of(test_classes.get(i)?)? == bottom),
        (consistent_buckets, out_held),
        (pending, pending_held),
        s,
    )
}

fn copy_bucket(src: &[usize], held: &mut Held<'_>, s: &Scratch<'_>) -> Result<Vec<usize>, Error> {
    held.grow(size_of_val(src), s)?;
    let mut copy = Vec::with_capacity(src.len());
    for chunk in src.chunks(32) {
        poll(s.limits)?;
        copy.extend_from_slice(chunk);
    }
    Ok(copy)
}

type BucketSplit = (Vec<usize>, Vec<usize>);

/// Most clashes miss the entire bucket. Keep its original allocation until
/// the first covered member proves that pruning needs a partition.
pub(super) fn split_if_covered(
    bucket: &[usize],
    covered: impl Fn(usize) -> bool,
    held: &mut Held<'_>,
    scan: &mut TerminologyScan<'_>,
    s: &Scratch<'_>,
) -> Result<Option<BucketSplit>, Error> {
    for (i, &first) in bucket.iter().enumerate() {
        scan.step()?;
        if !covered(first) {
            continue;
        }
        let mut outside = copy_bucket(&bucket[..i], held, s)?;
        let mut inside = Vec::new();
        held.push_vec(&mut inside, first, s)?;
        for &item in &bucket[i + 1..] {
            scan.step()?;
            let dest = if covered(item) {
                &mut inside
            } else {
                &mut outside
            };
            held.push_vec(dest, item, s)?;
        }
        return Ok(Some((inside, outside)));
    }
    Ok(None)
}

fn absorb_results(
    (to_test, mut tested): Buckets<'_>,
    unsat: impl Fn(usize) -> Option<bool>,
    (consistent_buckets, out_held): (&mut Vec<Vec<usize>>, &mut Held<'_>),
    (pending, pending_held): (&mut Vec<Vec<usize>>, &mut Held<'_>),
    s: &Scratch<'_>,
) -> Result<bool, Error> {
    let to_test_len = to_test.len();
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    for (bi, bucket) in to_test.into_iter().enumerate() {
        scan.step()?;
        let Some(clash) = unsat(bi) else {
            return Ok(false);
        };
        let sat_ok = !clash;
        if sat_ok {
            tested.transfer(vec_bytes(&bucket), &mut out_held.bytes);
            out_held.push_vec(consistent_buckets, bucket, s)?;
        } else {
            let rem = to_test_len.saturating_sub(bi + 1);
            let ways = if bucket.len() >= 32 && pending.len() + rem + 8 <= MAX_BATCH_TESTS {
                8
            } else if bucket.len() >= 8 && pending.len() + rem + 4 <= MAX_BATCH_TESTS {
                4
            } else {
                2
            };
            let chunk = bucket.len().div_ceil(ways);
            for part in bucket.chunks(chunk) {
                let mut piece = Vec::new();
                pending_held.reserve_vec(&mut piece, part.len(), s)?;
                for &item in part {
                    scan.step()?;
                    piece.push(item);
                }
                pending_held.push_vec(pending, piece, s)?;
            }
            let bytes = vec_bytes(&bucket);
            drop(bucket);
            tested.release(bytes);
        }
    }
    Ok(true)
}

fn pos_proxy(i: usize) -> Class {
    Class::new(format!("{POS_PROXY_PREFIX}{i}"))
}

fn neg_proxy(i: usize) -> Class {
    Class::new(format!("{NEG_PROXY_PREFIX}{i}"))
}

fn is_proxy(iri: &str) -> bool {
    iri.starts_with(POS_PROXY_PREFIX)
        || iri.starts_with(NEG_PROXY_PREFIX)
        || iri.starts_with(SENTINEL_PREFIX)
}

pub(in crate::classify) fn is_pure_complement_def(ax: &K) -> bool {
    pure_complement_def(ax).is_some()
}

fn pure_complement_def(ax: &K) -> Option<(&Class, &C)> {
    let K::EquivalentClasses(cs) = ax else {
        return None;
    };
    if cs.len() != 2 {
        return None;
    }
    let mut it = cs.iter();
    let (a, b) = (it.next()?, it.next()?);
    let (cls, comp) = match (a, b) {
        (C::Class(k), C::ObjectComplementOf(inner))
        | (C::ObjectComplementOf(inner), C::Class(k)) => (k, inner.as_ref()),
        _ => return None,
    };
    if matches!(
        cls.as_str(),
        crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
    ) || matches!(comp, C::ObjectComplementOf(_))
    {
        return None;
    }
    Some((cls, comp))
}

fn forbidden_axiom_kind(ax: &K) -> bool {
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
            | K::DlSafeRule(..)
            | K::Declaration(Entity::NamedIndividual(_))
            | K::SubDataPropertyOf(..)
            | K::EquivalentDataProperties(_)
            | K::DisjointDataProperties(_)
            | K::DataPropertyDomain(..)
            | K::DataPropertyRange(..)
            | K::FunctionalDataProperty(_)
            | K::DatatypeDefinition(..)
    )
}

fn axiom_has_negative_constraint(ax: &K, left: &mut usize) -> bool {
    fn expr_has_neg(e: &C, pos: bool, left: &mut usize) -> bool {
        let Some(next) = left.checked_sub(1) else {
            return true;
        };
        *left = next;
        match e {
            C::Class(k) => pos && k.as_str() == crate::vocab::OWL_NOTHING,
            C::ObjectComplementOf(_) => true,
            C::ObjectMaxCardinality(0, _, f) | C::ObjectExactCardinality(0, _, f) => {
                pos || f.as_deref().is_some_and(|f| expr_has_neg(f, !pos, left))
            }
            C::DataSomeValuesFrom(..)
            | C::DataAllValuesFrom(..)
            | C::DataHasValue(..)
            | C::DataMinCardinality(..)
            | C::DataMaxCardinality(..)
            | C::DataExactCardinality(..) => true,
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                cs.iter().any(|c| expr_has_neg(c, pos, left))
            }
            C::ObjectSomeValuesFrom(_, f) | C::ObjectAllValuesFrom(_, f) => {
                expr_has_neg(f, pos, left)
            }
            C::ObjectMinCardinality(_, _, Some(f)) => expr_has_neg(f, pos, left),
            C::ObjectMaxCardinality(_, _, Some(f)) => expr_has_neg(f, !pos, left),
            C::ObjectExactCardinality(_, _, Some(f)) => {
                expr_has_neg(f, pos, left) || expr_has_neg(f, !pos, left)
            }
            _ => false,
        }
    }
    match ax {
        K::DisjointClasses(_)
        | K::DisjointUnion(..)
        | K::DisjointObjectProperties(_)
        | K::DisjointDataProperties(_)
        | K::IrreflexiveObjectProperty(_)
        | K::AsymmetricObjectProperty(_)
        | K::DatatypeDefinition(..)
        | K::DataPropertyDomain(..)
        | K::DataPropertyRange(..)
        | K::FunctionalDataProperty(_) => true,
        K::SubClassOf(l, r) => expr_has_neg(l, false, left) || expr_has_neg(r, true, left),
        K::EquivalentClasses(cs) => cs
            .iter()
            .any(|c| expr_has_neg(c, true, left) || expr_has_neg(c, false, left)),
        K::ObjectPropertyDomain(_, c) | K::ObjectPropertyRange(_, c) => expr_has_neg(c, true, left),
        _ => false,
    }
}

fn shares_sorted_u32(a: &[u32], b: &[u32]) -> bool {
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    false
}

fn metered_closure<'m>(
    tax: &Taxonomy,
    s: &Scratch<'m>,
) -> Result<Option<(Closure, Held<'m>)>, Error> {
    let mark = s.meter.mark();
    match closure(tax, false, s) {
        Ok(Some(c)) => {
            let bytes = s.meter.mark().saturating_sub(mark);
            Ok(Some((
                c,
                Held {
                    meter: s.meter,
                    bytes,
                },
            )))
        }
        Ok(None) => {
            s.meter.free(s.meter.mark().saturating_sub(mark));
            Ok(None)
        }
        Err(e) => {
            s.meter.free(s.meter.mark().saturating_sub(mark));
            Err(e)
        }
    }
}

/// Fast check before Tier D: whether `rows` has at least `min_defs` pure complement
/// definitions beside a Horn, individual-free, nominal-free, datatype-free core.
pub(in crate::classify) fn applies(
    rows: &[&K],
    min_defs: usize,
    limits: &Limits,
) -> Result<bool, Error> {
    let mut def_count = 0usize;
    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(256) {
            poll(limits)?;
        }
        if !logical(ax) {
            continue;
        }
        if forbidden_axiom_kind(ax) {
            return Ok(false);
        }
        if pure_complement_def(ax).is_some() {
            def_count += 1;
        }
    }
    if def_count < min_defs {
        return Ok(false);
    }
    let accept = |n: usize| limits.max_memory.is_none_or(|cap| n <= cap);
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits,
        work: Cell::new(0),
    };
    let found = match detect(rows, min_defs, &s) {
        Ok(det) => det.is_some(),
        Err(Error::Memory { .. }) => false,
        Err(e) => return Err(e),
    };
    debug_assert_eq!(meter.mark(), 0);
    Ok(found)
}

fn detect<'a, 'm>(
    rows: &[&'a K],
    min_defs: usize,
    s: &Scratch<'m>,
) -> Result<Option<Detected<'a, 'm>>, Error> {
    let limits = s.limits;
    let mut det_held = Held::new(s.meter);
    let mut def_classes_held = Held::new(s.meter);
    let mut core: Vec<&'a K> = Vec::new();
    let mut defs: Vec<(&'a Class, &'a C)> = Vec::new();
    let mut def_classes: BTreeSet<&'a str> = BTreeSet::new();
    let mut disjoint_sets: Vec<Vec<&'a Class>> = Vec::new();
    let mut has_negatives = false;

    for (i, &ax) in rows.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        if !logical(ax) {
            continue;
        }
        if forbidden_axiom_kind(ax) {
            return Ok(None);
        }
        let is_decl = matches!(ax, K::Declaration(_));
        let mut forbidden = false;
        let mut mentions_bottom_prop = false;
        visit_axiom_entities(ax, &mut |e| {
            match e {
                EntityRef::NamedIndividual(_) | EntityRef::AnonymousIndividual => forbidden = true,
                EntityRef::DataProperty(_) | EntityRef::Datatype(_) if !is_decl => {
                    forbidden = true;
                }
                EntityRef::Class(c)
                    if c.as_str().starts_with(dl_reduce::PREFIX) || guarded::ours(c.as_str()) =>
                {
                    forbidden = true;
                }
                EntityRef::ObjectProperty(p)
                    if p.as_str() == crate::vocab::OWL_TOP_OBJECT_PROPERTY =>
                {
                    forbidden = true;
                }
                EntityRef::ObjectProperty(p)
                    if p.as_str() == crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY =>
                {
                    mentions_bottom_prop = true;
                }
                _ => {}
            }
            Ok::<(), Error>(())
        })?;
        if forbidden {
            return Ok(None);
        }
        if mentions_bottom_prop {
            has_negatives = true;
        }

        if let Some((cls, inner)) = pure_complement_def(ax) {
            if def_classes.contains(cls.as_str()) {
                return Ok(None);
            }
            def_classes_held.grow(size_of::<&str>().saturating_mul(2), s)?;
            def_classes.insert(cls.as_str());
            let mut probe_held = Held::new(s.meter);
            probe_held.grow(
                size_of::<K>().saturating_add(dl_reduce::axiom_retained_heap_bytes(ax)),
                s,
            )?;
            let probe_ax =
                K::EquivalentClasses([C::Class(cls.clone()), inner.clone()].into_iter().collect());
            let is_horn = dl::is_horn_polled(&probe_ax, &mut || poll(limits))?;
            drop(probe_ax);
            drop(probe_held);
            if !is_horn {
                return Ok(None);
            }
            det_held.push_vec(&mut defs, (cls, inner), s)?;
            continue;
        }

        if !is_decl && !dl::is_horn_polled(ax, &mut || poll(limits))? {
            return Ok(None);
        }
        let mut neg_left = EXPR_NODES;
        if axiom_has_negative_constraint(ax, &mut neg_left) {
            has_negatives = true;
        }
        if let K::DisjointClasses(cs) = ax {
            let mut named_held = Held::new(s.meter);
            let mut named: Vec<&'a Class> = Vec::new();
            for c in cs.iter() {
                if let C::Class(k) = c
                    && !matches!(
                        k.as_str(),
                        crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                    )
                {
                    named_held.push_vec(&mut named, k, s)?;
                }
            }
            if named.len() >= 2 {
                det_held.push_vec(&mut disjoint_sets, named, s)?;
                det_held.bytes = det_held.bytes.saturating_add(named_held.bytes);
                named_held.bytes = 0;
            }
        }
        det_held.push_vec(&mut core, ax, s)?;
    }

    if defs.len() < min_defs {
        return Ok(None);
    }

    // Verify purity: no defined class `D_i` may appear in any non-declaration core axiom or
    // inside any definition's `E_j`.
    for (i, &ax) in core.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        if matches!(ax, K::Declaration(_)) {
            continue;
        }
        let mut leaked = false;
        visit_axiom_entities(ax, &mut |e| {
            if let EntityRef::Class(c) = e
                && def_classes.contains(c.as_str())
            {
                leaked = true;
            }
            Ok::<(), Error>(())
        })?;
        if leaked {
            return Ok(None);
        }
    }
    for (i, &(_, inner)) in defs.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        let mut leaked = false;
        let mut probe_held = Held::new(s.meter);
        probe_held.grow(
            size_of::<K>()
                .saturating_add(dl_reduce::ce_retained_bytes(inner))
                .saturating_add(crate::vocab::OWL_THING.len()),
            s,
        )?;
        let probe = K::SubClassOf(inner.clone(), thing());
        visit_axiom_entities(&probe, &mut |e| {
            if let EntityRef::Class(c) = e
                && def_classes.contains(c.as_str())
            {
                leaked = true;
            }
            Ok::<(), Error>(())
        })?;
        drop(probe);
        drop(probe_held);
        if leaked {
            return Ok(None);
        }
    }
    drop(def_classes);
    drop(def_classes_held);

    Ok(Some(Detected {
        core,
        defs,
        disjoint_sets,
        has_negatives,
        _held: det_held,
    }))
}

/// Classifies an ontology whose only non-Horn axioms are at least `min_defs` pure complement
/// definitions `D_i ≡ ¬E_i` beside a Horn, individual-free, nominal-free, datatype-free core.
pub(in crate::classify) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    held: usize,
    min_defs: usize,
    effort: &mut Effort,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    let start = Instant::now();
    let retained = sat.pre_plan_live_bytes_poll(session.held.saturating_add(held), limits)?;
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
    let result = classify_inner(
        sat, rows, session, retained, min_defs, effort, start, &meter, &s,
    );
    debug_assert_eq!(
        meter.mark(),
        0,
        "complement::classify leaked {} metered bytes on exit",
        meter.mark()
    );
    result
}

#[allow(clippy::too_many_arguments)]
fn classify_inner<'m>(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    retained: usize,
    min_defs: usize,
    effort: &mut Effort,
    start: Instant,
    meter: &'m Meter<'m>,
    s: &Scratch<'m>,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    let Some(det) = detect(rows, min_defs, s)? else {
        return Ok(None);
    };

    let beside = |meter: &Meter<'_>| {
        retained
            .saturating_sub(session.held)
            .saturating_add(meter.mark())
    };

    let m = det.defs.len();
    let mut pos_axioms = MeteredAxioms::with_capacity(m, s)?;
    for (i, &(_, inner)) in det.defs.iter().enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        let pos_ax = K::SubClassOf(C::Class(pos_proxy(i)), inner.clone());
        pos_axioms.push(pos_ax, s)?;
    }

    let run_horn = |base_refs: &[&K],
                    extra1: &[K],
                    extra2: &[K],
                    tests_only: bool,
                    runs: &mut usize|
     -> Result<Option<HornRun<'m>>, Error> {
        let len = base_refs.len() + extra1.len() + extra2.len();
        let mut refs_held = Held::new(meter);
        let mut refs: Vec<&K> = Vec::new();
        refs_held.reserve_vec(&mut refs, len, s)?;
        refs_held.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>(), s)?;
        let mut scan = TerminologyScan { limits, steps: 0 };
        for ax in base_refs.iter().copied().chain(extra1).chain(extra2) {
            scan.step()?;
            refs.push(ax);
        }
        let with = beside(meter);
        let answer = if tests_only {
            *runs += 1;
            let mut probe = Saturation::new();
            probe.clash_tests_only = true;
            match session.exact(&mut probe, &refs, None, with, true) {
                Ok(Some((ok, tax, stats))) => Ok(Some((probe, ok, tax, stats))),
                Ok(None) | Err(Error::Memory { .. }) => Ok(None),
                Err(e) => Err(e),
            }
        } else {
            component(session, &refs, with, true, true, runs)
        };
        drop(refs);
        drop(refs_held);
        let Some((sub, ok, tax, stats)) = answer? else {
            return Ok(None);
        };
        let state = stats
            .memory
            .saturating_sub(session.held.saturating_add(with))
            .saturating_sub(stats.taxonomy_memory)
            .saturating_add(size_of::<Saturation>());
        let mut sat_held = Held::new(meter);
        sat_held.grow(state, s)?;
        let live = Live {
            sat: sub,
            held: sat_held,
        };
        let mut tax_held = Held::new(meter);
        tax_held.grow(tax.estimated_bytes(), s)?;
        Ok(Some((live, ok, tax, tax_held, stats, with)))
    };

    let finish = |sat: &mut Saturation,
                  live: Live<'m>,
                  consistent: bool,
                  tax: Taxonomy,
                  tax_held: Held<'m>,
                  mut stats: Stats,
                  with: usize|
     -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
        drop(tax_held);
        let live_bytes = beside(meter).saturating_add(tax.estimated_bytes());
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
        answer.no_counting = sat.no_counting;
        answer.projected = true;
        *sat = answer;
        drop(held);
        Ok(Some((consistent, tax, stats)))
    };

    // Fast path for existential definitions `D_i ≡ ¬∃r_i.X_i` with named fillers `X_i`:
    // classify `O_pos = O_core ∪ {P_i^+ ⊑ E_i} ∪ {X_i ⊓ S_1 ⊑ S_2}` without any `E_i ⊑ P_i^-`
    // automata and read the exact preorder `E_j ⊑ E_i` and `⊤ ⊑ E_i` directly from `O_pos`'s
    // saturated link graph when every `r_i` is uncounted, non-universal, non-empty, and
    // letter-closed. The inert sentinel conjunctions `X_i ⊓ S_1 ⊑ S_2` keep every queried
    // filler `X_i` (and every class that can derive it) out of Horn absorption so R3 never
    // discards a queried filler label from a witness context.
    let mut exist_specs_held = Held::new(meter);
    let mut exist_specs_vec: Vec<(&ObjectPropertyExpression, &Class)> = Vec::new();
    let mut all_exist_named = true;
    for &(_, inner) in &det.defs {
        if let C::ObjectSomeValuesFrom(prop, filler) = inner
            && let C::Class(cls) = filler.as_ref()
        {
            exist_specs_held.push_vec(&mut exist_specs_vec, (prop, cls), s)?;
        } else {
            all_exist_named = false;
            break;
        }
    }
    if !all_exist_named {
        exist_specs_vec.clear();
        drop(exist_specs_vec);
        drop(exist_specs_held);
        exist_specs_vec = Vec::new();
        exist_specs_held = Held::new(meter);
    }

    let mut fast_result: Option<FastPhase1<'m>> = None;
    if all_exist_named {
        let mut sentinel_axioms = MeteredAxioms::new(meter);
        let mut seen_fillers: BTreeSet<&str> = BTreeSet::new();
        let mut seen_held = Held::new(meter);
        let s1 = Class::new(format!("{SENTINEL_PREFIX}1"));
        let s2 = Class::new(format!("{SENTINEL_PREFIX}2"));
        for (i, &(_, cls)) in exist_specs_vec.iter().enumerate() {
            if i.is_multiple_of(256) {
                poll(limits)?;
            }
            if matches!(
                cls.as_str(),
                crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
            ) {
                continue;
            }
            if !seen_fillers.contains(cls.as_str()) {
                seen_held.grow(size_of::<&str>().saturating_mul(2), s)?;
                seen_fillers.insert(cls.as_str());
                let lhs = C::ObjectIntersectionOf(
                    [C::Class(cls.clone()), C::Class(s1.clone())]
                        .into_iter()
                        .collect(),
                );
                sentinel_axioms.push(K::SubClassOf(lhs, C::Class(s2.clone())), s)?;
            }
        }
        drop(seen_fillers);
        drop(seen_held);

        let pos_run = run_horn(
            &det.core,
            pos_axioms.as_slice(),
            sentinel_axioms.as_slice(),
            false,
            &mut effort.runs,
        )?;
        drop(sentinel_axioms);
        let Some((pos_live, consistent, pos_tax, pos_tax_held, pos_stats, _pos_with)) = pos_run
        else {
            return Ok(None);
        };
        if !consistent {
            drop((pos_live, pos_tax, pos_tax_held, pos_stats));
            drop(pos_axioms);
            drop(exist_specs_vec);
            drop(exist_specs_held);
            let mut decls = MeteredAxioms::with_capacity(m, s)?;
            for &(d, _) in &det.defs {
                decls.push(K::Declaration(Entity::Class(d.clone())), s)?;
            }
            let Some((ans_live, false, ans_tax, ans_tax_held, ans_stats, ans_with)) =
                run_horn(&det.core, decls.as_slice(), &[], false, &mut effort.runs)?
            else {
                return Ok(None);
            };
            drop(decls);
            return finish(
                sat,
                ans_live,
                false,
                ans_tax,
                ans_tax_held,
                ans_stats,
                ans_with,
            );
        }
        if let Some((def_unsat, e_above_def, pre_held)) = try_fast_existential_preorder(
            &pos_live.sat,
            &pos_tax,
            &pos_stats,
            &det,
            &exist_specs_vec,
            s,
            limits,
        )? {
            let (func_sigs, func_held) = extract_func_disj_sigs(&pos_live.sat, &pos_tax, &det, s)?;
            drop((pos_live, pos_stats));
            fast_result = Some((
                pos_tax,
                pos_tax_held,
                def_unsat,
                e_above_def,
                pre_held,
                func_sigs,
                func_held,
            ));
        } else {
            drop((pos_live, pos_tax, pos_tax_held, pos_stats));
        }
    }
    drop(exist_specs_vec);
    drop(exist_specs_held);

    let (
        plus_tax,
        plus_tax_held,
        pos_node,
        pos_node_held,
        def_unsat,
        e_above_def,
        pre_held,
        func_sigs,
        func_held,
    ) = if let Some((
        pos_tax,
        pos_tax_held,
        def_unsat,
        e_above_def,
        pre_held,
        func_sigs,
        func_held,
    )) = fast_result
    {
        let mut pos_node_held = Held::new(meter);
        let mut pos_node: Vec<usize> = Vec::new();
        pos_node_held.reserve_vec(&mut pos_node, m, s)?;
        for i in 0..m {
            if i.is_multiple_of(256) {
                poll(limits)?;
            }
            let Some(n) = pos_tax.node_of(&pos_proxy(i)) else {
                return Ok(None);
            };
            pos_node.push(n);
        }
        (
            pos_tax,
            pos_tax_held,
            pos_node,
            pos_node_held,
            def_unsat,
            e_above_def,
            pre_held,
            func_sigs,
            func_held,
        )
    } else {
        // General Phase 1: classify O_1 = O_core ∪ {P_i^+ ⊑ E_i, E_i ⊑ P_i^-}.
        let mut neg_axioms = MeteredAxioms::with_capacity(m, s)?;
        for (i, &(_, inner)) in det.defs.iter().enumerate() {
            if i.is_multiple_of(128) {
                poll(limits)?;
            }
            let neg_ax = K::SubClassOf(inner.clone(), C::Class(neg_proxy(i)));
            neg_axioms.push(neg_ax, s)?;
        }
        let plus_run = run_horn(
            &det.core,
            pos_axioms.as_slice(),
            neg_axioms.as_slice(),
            false,
            &mut effort.runs,
        )?;
        drop(neg_axioms);
        let Some((plus_live, consistent, plus_tax, plus_tax_held, plus_stats, _plus_with)) =
            plus_run
        else {
            return Ok(None);
        };

        if !consistent {
            drop((plus_live, plus_tax, plus_tax_held, plus_stats));
            drop(pos_axioms);
            let mut decls = MeteredAxioms::with_capacity(m, s)?;
            for &(d, _) in &det.defs {
                decls.push(K::Declaration(Entity::Class(d.clone())), s)?;
            }
            let Some((ans_live, false, ans_tax, ans_tax_held, ans_stats, ans_with)) =
                run_horn(&det.core, decls.as_slice(), &[], false, &mut effort.runs)?
            else {
                return Ok(None);
            };
            drop(decls);
            return finish(
                sat,
                ans_live,
                false,
                ans_tax,
                ans_tax_held,
                ans_stats,
                ans_with,
            );
        }
        let (func_sigs, func_held) = extract_func_disj_sigs(&plus_live.sat, &plus_tax, &det, s)?;
        drop((plus_live, plus_stats));

        let (Some(top), Some(bot)) = (
            plus_tax.node_of_iri(crate::vocab::OWL_THING),
            plus_tax.node_of_iri(crate::vocab::OWL_NOTHING),
        ) else {
            return Ok(None);
        };
        let n_nodes = plus_tax.nodes().len();
        let mut pos_node_held = Held::new(meter);
        let mut pos_node: Vec<usize> = Vec::new();
        pos_node_held.reserve_vec(&mut pos_node, m, s)?;
        let mut neg_scratch_held = Held::new(meter);
        let mut neg_node: Vec<usize> = Vec::new();
        let mut neg_at_node: Vec<Vec<usize>> = Vec::new();
        neg_scratch_held.reserve_vec(&mut neg_node, m, s)?;
        neg_scratch_held.reserve_vec(&mut neg_at_node, n_nodes, s)?;
        neg_at_node.resize_with(n_nodes, Vec::new);
        for i in 0..m {
            if i.is_multiple_of(256) {
                poll(limits)?;
            }
            let (Some(pn), Some(nn)) = (
                plus_tax.node_of(&pos_proxy(i)),
                plus_tax.node_of(&neg_proxy(i)),
            ) else {
                return Ok(None);
            };
            pos_node.push(pn);
            neg_node.push(nn);
            neg_scratch_held.push_vec(&mut neg_at_node[nn], i, s)?;
        }
        let Some((tmp_rows, tmp_rows_held)) = metered_closure(&plus_tax, s)? else {
            return Ok(None);
        };
        let mut pre_held = Held::new(meter);
        let mut def_unsat: Vec<bool> = Vec::new();
        let mut e_above_def: Vec<Vec<usize>> = Vec::new();
        pre_held.reserve_vec(&mut def_unsat, m, s)?;
        pre_held.reserve_vec(&mut e_above_def, m, s)?;
        for &nn in &neg_node {
            def_unsat.push(nn == top);
        }
        e_above_def.resize_with(m, Vec::new);
        for j in 0..m {
            if def_unsat[j] || pos_node[j] == bot {
                continue;
            }
            let pn = pos_node[j];
            if !s.spend(1 + tmp_rows.above[pn].len())? {
                return Ok(None);
            }
            let ab = &mut e_above_def[j];
            for x in std::iter::once(pn).chain(tmp_rows.above[pn].iter().map(|&u| u as usize)) {
                for &i in &neg_at_node[x] {
                    if pos_node[i] != bot && !def_unsat[i] {
                        pre_held.push_vec(ab, i, s)?;
                    }
                }
            }
            ab.sort_unstable();
            ab.dedup();
        }
        drop(tmp_rows);
        drop(tmp_rows_held);
        drop(neg_at_node);
        drop(neg_node);
        drop(neg_scratch_held);
        (
            plus_tax,
            plus_tax_held,
            pos_node,
            pos_node_held,
            def_unsat,
            e_above_def,
            pre_held,
            func_sigs,
            func_held,
        )
    };

    drop(pos_axioms);

    let (Some(top), Some(bot)) = (
        plus_tax.node_of_iri(crate::vocab::OWL_THING),
        plus_tax.node_of_iri(crate::vocab::OWL_NOTHING),
    ) else {
        return Ok(None);
    };
    let n_nodes = plus_tax.nodes().len();
    let mut phase2_held = Held::new(meter);
    let mut node_core_rep: Vec<Option<Class>> = Vec::new();
    phase2_held.reserve_vec(&mut node_core_rep, n_nodes, s)?;
    node_core_rep.resize(n_nodes, None);
    for (x, node) in plus_tax.nodes().iter().enumerate() {
        for c in &node.classes {
            if !is_proxy(c.as_str())
                && !matches!(
                    c.as_str(),
                    crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
                )
            {
                phase2_held.grow(c.as_str().len(), s)?;
                node_core_rep[x] = Some(c.clone());
                break;
            }
        }
    }

    let mut generators = MeteredAxioms::new(meter);
    for &(d, _) in &det.defs {
        generators.push(K::Declaration(Entity::Class(d.clone())), s)?;
    }

    let Some((plus_rows, plus_rows_held)) = metered_closure(&plus_tax, s)? else {
        return Ok(None);
    };

    // Phase 2: condense equivalent `E_i` into groups and emit the exact reversed Hasse
    // diagram `D_h ⊑ D_g`.
    let mut active_defs: Vec<usize> = Vec::new();
    for i in 0..m {
        if def_unsat[i] {
            generators.push(K::SubClassOf(C::Class(det.defs[i].0.clone()), nothing()), s)?;
        } else if pos_node[i] == bot {
            generators.push(K::SubClassOf(thing(), C::Class(det.defs[i].0.clone())), s)?;
        } else {
            phase2_held.push_vec(&mut active_defs, i, s)?;
        }
    }

    // Condense equivalent definitions (`e_above_def[j] == e_above_def[i]`) into groups.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    {
        let mut group_map: BTreeMap<&[usize], Vec<usize>> = BTreeMap::new();
        let mut map_held = Held::new(meter);
        for &j in &active_defs {
            let key = e_above_def[j].as_slice();
            if !group_map.contains_key(key) {
                map_held.grow(
                    (size_of::<&[usize]>() + size_of::<Vec<usize>>()).saturating_mul(2),
                    s,
                )?;
                group_map.insert(key, Vec::new());
            }
            let entry = group_map.get_mut(key).expect("just inserted");
            map_held.push_vec(entry, j, s)?;
        }
        phase2_held.reserve_vec(&mut groups, group_map.len(), s)?;
        for pids in group_map.into_values() {
            let b = vec_bytes(&pids);
            phase2_held.grow(b, s)?;
            groups.push(pids);
        }
    }
    let g_count = groups.len();
    let mut def_to_group: Vec<usize> = Vec::new();
    phase2_held.reserve_vec(&mut def_to_group, m, s)?;
    def_to_group.resize(m, usize::MAX);
    for (g, pids) in groups.iter().enumerate() {
        for &pid in pids {
            def_to_group[pid] = g;
        }
        let first = det.defs[pids[0]].0;
        for &pid in &pids[1..] {
            let other = det.defs[pid].0;
            generators.push(
                K::SubClassOf(C::Class(first.clone()), C::Class(other.clone())),
                s,
            )?;
            generators.push(
                K::SubClassOf(C::Class(other.clone()), C::Class(first.clone())),
                s,
            )?;
        }
    }

    let mut g_above: Vec<Vec<usize>> = Vec::new();
    phase2_held.reserve_vec(&mut g_above, g_count, s)?;
    for (g, pids) in groups.iter().enumerate() {
        let mut ga: Vec<usize> = Vec::new();
        for &i in &e_above_def[pids[0]] {
            let h = def_to_group[i];
            if h != g {
                phase2_held.push_vec(&mut ga, h, s)?;
            }
        }
        ga.sort_unstable();
        ga.dedup();
        g_above.push(ga);
    }
    drop((def_unsat, e_above_def, pre_held));

    // Direct (Hasse) parents/children over proxy groups: `h ∈ proxy_parents[g]` iff `E_g ⊑ E_h`
    // directly -> emit `D_h ⊑ D_g`. Sort each ancestor list by descending `g_above[h].len()`
    // so closest parents come first, stamping covered ancestors in O(1).
    let mut proxy_parents: Vec<Vec<usize>> = Vec::new();
    let mut proxy_children: Vec<Vec<usize>> = Vec::new();
    phase2_held.reserve_vec(&mut proxy_parents, g_count, s)?;
    phase2_held.reserve_vec(&mut proxy_children, g_count, s)?;
    proxy_parents.resize_with(g_count, Vec::new);
    proxy_children.resize_with(g_count, Vec::new);
    {
        let mut hasse_held = Held::new(meter);
        let mut cov_mark: Vec<u32> = Vec::new();
        hasse_held.reserve_vec(&mut cov_mark, g_count, s)?;
        cov_mark.resize(g_count, 0u32);
        let mut cov_stamp: u32 = 0;
        let mut ga_sorted: Vec<usize> = Vec::new();
        for g in 0..g_count {
            if g.is_multiple_of(128) {
                poll(limits)?;
            }
            ga_sorted.clear();
            hasse_held.reserve_vec(&mut ga_sorted, g_above[g].len(), s)?;
            ga_sorted.extend_from_slice(&g_above[g]);
            ga_sorted
                .sort_unstable_by(|&a, &b| g_above[b].len().cmp(&g_above[a].len()).then(a.cmp(&b)));
            cov_stamp = cov_stamp.wrapping_add(1);
            if cov_stamp == 0 {
                cov_mark.fill(0);
                cov_stamp = 1;
            }
            for &h in &ga_sorted {
                if cov_mark[h] == cov_stamp {
                    continue;
                }
                if !s.spend(1 + g_above[h].len())? {
                    return Ok(None);
                }
                phase2_held.push_vec(&mut proxy_parents[g], h, s)?;
                phase2_held.push_vec(&mut proxy_children[h], g, s)?;
                let dh = det.defs[groups[h][0]].0;
                let dg = det.defs[groups[g][0]].0;
                generators.push(K::SubClassOf(C::Class(dh.clone()), C::Class(dg.clone())), s)?;
                cov_mark[h] = cov_stamp;
                for &anc in &g_above[h] {
                    cov_mark[anc] = cov_stamp;
                }
            }
        }
    }

    // Phase 3: exact Core-vs-Defined clashes (`A ⊓ P_g^+ ⊑ ⊥ <=> A ⊑ D_g`) using ONLY
    // `O_core ∪ pos_axioms` (no negative proxies, no proxy automata).
    if det.has_negatives && g_count > 0 {
        let mut phase3_held = Held::new(meter);
        let mut active_core_nodes: Vec<usize> = Vec::new();
        for (x, rep) in node_core_rep.iter().enumerate() {
            if x != top && x != bot && rep.is_some() {
                phase3_held.push_vec(&mut active_core_nodes, x, s)?;
            }
        }
        if !active_core_nodes.is_empty() {
            let mut core_children: Vec<Vec<usize>> = Vec::new();
            let mut core_parents: Vec<Vec<usize>> = Vec::new();
            phase3_held.reserve_vec(&mut core_children, n_nodes, s)?;
            phase3_held.reserve_vec(&mut core_parents, n_nodes, s)?;
            core_children.resize_with(n_nodes, Vec::new);
            core_parents.resize_with(n_nodes, Vec::new);
            {
                let mut dag_held = Held::new(meter);
                let mut visited: Vec<u32> = Vec::new();
                dag_held.reserve_vec(&mut visited, n_nodes, s)?;
                visited.resize(n_nodes, 0u32);
                let mut stamp = 0u32;
                let mut stack: Vec<usize> = Vec::new();
                for &x in &active_core_nodes {
                    stamp += 1;
                    stack.clear();
                    for &p in &plus_tax.node(x).parents {
                        if p != top && p != bot && visited[p] != stamp {
                            visited[p] = stamp;
                            dag_held.push_vec(&mut stack, p, s)?;
                        }
                    }
                    while let Some(u) = stack.pop() {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        if node_core_rep[u].is_some() {
                            phase3_held.push_vec(&mut core_children[u], x, s)?;
                            phase3_held.push_vec(&mut core_parents[x], u, s)?;
                        } else {
                            for &p in &plus_tax.node(u).parents {
                                if p != top && p != bot && visited[p] != stamp {
                                    visited[p] = stamp;
                                    dag_held.push_vec(&mut stack, p, s)?;
                                }
                            }
                        }
                    }
                }
            }

            // Step 3a: cover direct DisjointClasses(U, V) clashes via maximal proxy groups
            // under V (`P_g^+ ⊑ V`), emitting `U ⊑ D_g`, WITHOUT expanding `O(N²)` pairs.
            let mut disj_groups: Vec<Vec<usize>> = Vec::new();
            let mut disj_nodes: Vec<usize> = Vec::new();
            for set in &det.disjoint_sets {
                if !s.spend(1 + set.len())? {
                    return Ok(None);
                }
                let mut nodes: Vec<usize> = Vec::new();
                let mut nodes_held = Held::new(meter);
                for c in set {
                    if let Some(n) = plus_tax.node_of(c).filter(|&n| n != top && n != bot) {
                        nodes_held.push_vec(&mut nodes, n, s)?;
                    }
                }
                nodes.sort_unstable();
                nodes.dedup();
                if nodes.len() >= 2 {
                    for &n in &nodes {
                        phase3_held.push_vec(&mut disj_nodes, n, s)?;
                    }
                    phase3_held.push_vec(&mut disj_groups, nodes, s)?;
                    phase3_held.bytes = phase3_held.bytes.saturating_add(nodes_held.bytes);
                    nodes_held.bytes = 0;
                }
            }
            disj_nodes.sort_unstable();
            disj_nodes.dedup();

            let mut disj_idx_of: Vec<u32> = Vec::new();
            phase3_held.reserve_vec(&mut disj_idx_of, n_nodes, s)?;
            disj_idx_of.resize(n_nodes, u32::MAX);
            for (di, &dn) in disj_nodes.iter().enumerate() {
                disj_idx_of[dn] = di as u32;
            }
            let mut node_disj_sets: Vec<Vec<u32>> = Vec::new();
            phase3_held.reserve_vec(&mut node_disj_sets, disj_nodes.len(), s)?;
            node_disj_sets.resize_with(disj_nodes.len(), Vec::new);
            for (si, set) in disj_groups.iter().enumerate() {
                if !s.spend(1 + set.len())? {
                    return Ok(None);
                }
                for &n in set {
                    let di = disj_idx_of[n] as usize;
                    phase3_held.push_vec(&mut node_disj_sets[di], si as u32, s)?;
                }
            }

            let group_pos_node = |g: usize| pos_node[groups[g][0]];
            let group_under = |g: usize, h: usize| g == h || g_above[g].binary_search(&h).is_ok();

            let mut covered_clashes: Vec<(usize, usize)> = Vec::new();
            let mut covered_by_u: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
            let mut covered_by_u_held = Held::new(meter);
            let record_covered = |u: usize,
                                  g: usize,
                                  covered_clashes: &mut Vec<(usize, usize)>,
                                  covered_by_u: &mut FxHashMap<usize, Vec<usize>>,
                                  phase3_held: &mut Held<'m>,
                                  by_u_held: &mut Held<'m>|
             -> Result<(), Error> {
                phase3_held.push_vec(covered_clashes, (u, g), s)?;
                let entry = match covered_by_u.entry(u) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        by_u_held.grow(
                            (size_of::<usize>() + size_of::<Vec<usize>>()).saturating_mul(2),
                            s,
                        )?;
                        e.insert(Vec::new())
                    }
                };
                by_u_held.push_vec(entry, g, s)?;
                Ok(())
            };
            let is_covered_clash =
                |a: usize, g: usize, by_u: &FxHashMap<usize, Vec<usize>>| -> bool {
                    if let Some(gs) = by_u.get(&a)
                        && gs.iter().any(|&vg| group_under(g, vg))
                    {
                        return true;
                    }
                    plus_rows.above[a].iter().any(|&u_u32| {
                        by_u.get(&(u_u32 as usize))
                            .is_some_and(|gs| gs.iter().any(|&vg| group_under(g, vg)))
                    })
                };

            // Precompute maximal proxy groups under each disjoint node ONCE in O(sum |above|).
            if !disj_nodes.is_empty() {
                let mut under_held = Held::new(meter);
                let mut under_disj: Vec<Vec<usize>> = Vec::new();
                under_held.reserve_vec(&mut under_disj, disj_nodes.len(), s)?;
                under_disj.resize_with(disj_nodes.len(), Vec::new);
                for g in 0..g_count {
                    let pn = group_pos_node(g);
                    if !s.spend(1 + plus_rows.above[pn].len())? {
                        return Ok(None);
                    }
                    for anc in std::iter::once(pn as u32).chain(plus_rows.above[pn].iter().copied())
                    {
                        let di = disj_idx_of[anc as usize];
                        if di != u32::MAX {
                            under_held.push_vec(&mut under_disj[di as usize], g, s)?;
                        }
                    }
                }
                let mut max_under_disj: Vec<Vec<usize>> = Vec::new();
                under_held.reserve_vec(&mut max_under_disj, disj_nodes.len(), s)?;
                max_under_disj.resize_with(disj_nodes.len(), Vec::new);
                for (di, list) in under_disj.iter().enumerate() {
                    if list.is_empty() {
                        continue;
                    }
                    let v = disj_nodes[di] as u32;
                    for &g in list {
                        if !s.spend(1 + proxy_parents[g].len())? {
                            return Ok(None);
                        }
                        let has_parent_under_v = proxy_parents[g]
                            .iter()
                            .any(|&gp| plus_rows.has(group_pos_node(gp) as u32, v));
                        if !has_parent_under_v {
                            under_held.push_vec(&mut max_under_disj[di], g, s)?;
                        }
                    }
                }
                for set in &disj_groups {
                    let mut active_v: Vec<usize> = Vec::new();
                    for &v in set {
                        let di = disj_idx_of[v] as usize;
                        if !max_under_disj[di].is_empty() {
                            under_held.push_vec(&mut active_v, v, s)?;
                        }
                    }
                    if active_v.is_empty() {
                        continue;
                    }
                    for &u in set {
                        let Some(u_cls) = &node_core_rep[u] else {
                            continue;
                        };
                        for &v in &active_v {
                            if u == v {
                                continue;
                            }
                            let di = disj_idx_of[v] as usize;
                            for &g in &max_under_disj[di] {
                                if !s.spend(1)? {
                                    return Ok(None);
                                }
                                if is_covered_clash(u, g, &covered_by_u) {
                                    continue;
                                }
                                let dg = det.defs[groups[g][0]].0;
                                generators.push(
                                    K::SubClassOf(C::Class(u_cls.clone()), C::Class(dg.clone())),
                                    s,
                                )?;
                                record_covered(
                                    u,
                                    g,
                                    &mut covered_clashes,
                                    &mut covered_by_u,
                                    &mut phase3_held,
                                    &mut covered_by_u_held,
                                )?;
                            }
                        }
                    }
                }
            }

            // Anchor both directions without the Phase 1 proxies. Their
            // sentinel conjunctions would otherwise inhibit Horn absorption.
            let mut build_core = || -> Result<Option<CoreIndex<'m>>, Error> {
                if !all_exist_named || limits.max_memory.is_some_and(|m| beside(meter) > m / 2) {
                    return Ok(None);
                }
                let mut scan = TerminologyScan { limits, steps: 0 };
                let mut anchors = MeteredAxioms::new(meter);
                let mut seen = FxHashSet::default();
                let mut seen_held = Held::new(meter);
                for &(_, inner) in &det.defs {
                    scan.step()?;
                    let C::ObjectSomeValuesFrom(prop, _) = inner else {
                        return Ok(None);
                    };
                    if seen_held.insert_set(&mut seen, prop, s)? {
                        for (dir, r) in [("f", prop.clone()), ("i", prop.inverse())] {
                            let name = Class::new(format!("{SENTINEL_PREFIX}r{dir}{}", seen.len()));
                            anchors.push(
                                K::SubClassOf(
                                    C::Class(name),
                                    C::ObjectSomeValuesFrom(r, Box::new(thing())),
                                ),
                                s,
                            )?;
                        }
                    }
                }
                drop((seen, seen_held));
                let Some((mut live, true, tax, tax_held, _, _)) =
                    run_horn(&det.core, anchors.as_slice(), &[], false, &mut effort.runs)?
                else {
                    return Ok(None);
                };
                drop((anchors, tax, tax_held));
                if !core_sat_eligible(&live.sat) {
                    return Ok(None);
                }
                live.sat.ctx = Vec::new();
                live.sat.dynamic = None;
                live.sat.kept = None;
                let retained = live
                    .sat
                    .pre_plan_live_bytes_with_tick(size_of::<Saturation>(), &mut |_| scan.step())?;
                if retained < live.held.bytes {
                    meter.free(live.held.bytes - retained);
                    live.held.bytes = retained;
                } else {
                    live.held.grow(retained - live.held.bytes, s)?;
                }
                let mut held = Held::new(meter);
                let mut classes = Vec::new();
                let mut proxies = Vec::new();
                held.reserve_vec(&mut classes, node_core_rep.len(), s)?;
                held.reserve_vec(&mut proxies, groups.len(), s)?;
                for c in &node_core_rep {
                    scan.step()?;
                    classes.push(c.as_ref().and_then(|c| core_class_ex(&live.sat, c)));
                }
                for group in &groups {
                    scan.step()?;
                    let C::ObjectSomeValuesFrom(prop, filler) = det.defs[group[0]].1 else {
                        return Ok(None);
                    };
                    let C::Class(fc) = filler.as_ref() else {
                        return Ok(None);
                    };
                    let (Some(r), Some(f)) =
                        (core_role_of(&live.sat, prop), core_class_ex(&live.sat, fc))
                    else {
                        return Ok(None);
                    };
                    proxies.push((r, f));
                }
                Ok(Some(CoreIndex {
                    live,
                    classes,
                    proxies,
                    _held: held,
                }))
            };
            let core_live = match build_core() {
                Err(Error::Memory { .. }) => None,
                other => other?,
            };
            let mut scan = TerminologyScan { limits, steps: 0 };
            // A batch asks only whether its own test classes are empty. A
            // bottom-locality module preserving every symbol of the batch
            // gives exactly that answer. Each model of the module extends
            // to the core without changing any of the added constraints.
            // The sweep below also reads non-test classes and must still
            // run against the entire core.
            let stopped = OnceCell::new();
            let stop = || record_stop(limits, &stopped);
            let mark = meter.mark();
            let modules = if core_live.is_none() && g_count >= 1024 {
                match LocalityIndex::build(&det.core, &stop, meter) {
                    Ok(index) => Some(RefCell::new(index)),
                    Err(Stopped::Memory) => None,
                    Err(Stopped::Caller) => {
                        return Err(stopped.into_inner().unwrap_or(Error::Cancelled));
                    }
                }
            } else {
                None
            };
            let _modules_held = Held {
                meter,
                bytes: meter.mark() - mark,
            };
            let test_batch = |batch: &[K], runs: &mut usize| {
                let full = |runs: &mut usize| run_horn(&det.core, &[], batch, true, runs);
                let Some(loc) = &modules else {
                    return full(runs);
                };
                let mut seeds = Vec::new();
                let mut held = Held::new(meter);
                let mut scan = TerminologyScan { limits, steps: 0 };
                for ax in batch {
                    scan.step()?;
                    visit_axiom_entities(ax, &mut |e| {
                        scan.step()?;
                        match e {
                            EntityRef::Class(k) => held.push_vec(&mut seeds, k.as_str(), s),
                            EntityRef::ObjectProperty(p) => {
                                held.push_vec(&mut seeds, p.as_str(), s)
                            }
                            _ => Ok(()),
                        }
                    })?;
                }
                let stopped = OnceCell::new();
                let stop = || record_stop(limits, &stopped);
                let result = loc
                    .borrow_mut()
                    .bottom_module_iris(&seeds, None, &stop, meter);
                drop((seeds, held));
                let mut module = match result {
                    Ok(Some(m)) => m,
                    Ok(None) | Err(Stopped::Memory) => return full(runs),
                    Err(Stopped::Caller) => {
                        return Err(stopped.into_inner().unwrap_or(Error::Cancelled));
                    }
                };
                let result = run_horn(&module.axioms, &[], batch, true, runs);
                module.free(meter);
                result
            };

            let test_flags = |batch: &[K],
                              tests: &[Class],
                              runs: &mut usize|
             -> Result<Option<(Vec<bool>, Held<'m>)>, Error> {
                let Some((live, true, tax, _tax_held, _, _)) = test_batch(batch, runs)? else {
                    return Ok(None);
                };
                drop(live);
                let Some(bot) = tax.node_of_iri(crate::vocab::OWL_NOTHING) else {
                    return Ok(None);
                };
                let mut flags = Vec::new();
                let mut held = Held::new(meter);
                held.reserve_vec(&mut flags, tests.len(), s)?;
                let mut scan = TerminologyScan { limits, steps: 0 };
                for tc in tests {
                    scan.step()?;
                    let Some(node) = tax.node_of(tc) else {
                        return Ok(None);
                    };
                    flags.push(node == bot);
                }
                Ok(Some((flags, held)))
            };

            // Step 3a-extended: test `disj_nodes` against maximal existential proxy groups
            // whose filler lies under a `disj_node`. This immediately captures top-level
            // inverse-role clashes (e.g., `GO_0008150` vs `∃has_part.GO_0005575`) in one
            // batched Horn run before any bottom-up leaf testing starts.
            if !disj_nodes.is_empty() && disj_nodes.len() <= 64 {
                let mut ext_held = Held::new(meter);
                let mut filler_max_gs: Vec<usize> = Vec::new();
                for &v in &disj_nodes {
                    let mut under_v: Vec<usize> = Vec::new();
                    for (g, group) in groups.iter().enumerate() {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        if let C::ObjectSomeValuesFrom(_, filler) = det.defs[group[0]].1
                            && let C::Class(fc) = filler.as_ref()
                            && let Some(fn_id) = plus_tax.node_of(fc)
                            && plus_rows.has(fn_id as u32, v as u32)
                        {
                            ext_held.push_vec(&mut under_v, g, s)?;
                        }
                    }
                    for &g in &under_v {
                        if !proxy_parents[g]
                            .iter()
                            .any(|gp| under_v.binary_search(gp).is_ok())
                        {
                            ext_held.push_vec(&mut filler_max_gs, g, s)?;
                        }
                    }
                }
                filler_max_gs.sort_unstable();
                filler_max_gs.dedup();
                if !filler_max_gs.is_empty()
                    && disj_nodes.len().saturating_mul(filler_max_gs.len()) <= MAX_BATCH_TESTS
                {
                    let mut cand_pairs: Vec<(usize, usize)> = Vec::new();
                    for &u in &disj_nodes {
                        if node_core_rep[u].is_none() {
                            continue;
                        }
                        for &g in &filler_max_gs {
                            if !is_covered_clash(u, g, &covered_by_u) {
                                ext_held.push_vec(&mut cand_pairs, (u, g), s)?;
                            }
                        }
                    }
                    if !cand_pairs.is_empty() {
                        let result = if let Some(core) = &core_live {
                            core.run_core_queries(
                                cand_pairs.iter().map(|(a, p)| {
                                    (std::slice::from_ref(a), std::slice::from_ref(p))
                                }),
                                None,
                                session,
                                retained,
                                s,
                                &mut effort.runs,
                            )?
                        } else {
                            None
                        };
                        let result = if result.is_some() {
                            result
                        } else {
                            let mut batch_ax =
                                MeteredAxioms::with_capacity(cand_pairs.len() * 2, s)?;
                            let mut test_classes: Vec<Class> = Vec::new();
                            ext_held.reserve_vec(&mut test_classes, cand_pairs.len(), s)?;
                            for (ti, &(u, g)) in cand_pairs.iter().enumerate() {
                                let tc = Class::new(format!("{TEST_PREFIX}d{ti}"));
                                let u_cls = node_core_rep[u].clone().unwrap();
                                batch_ax.push(
                                    K::SubClassOf(C::Class(tc.clone()), C::Class(u_cls)),
                                    s,
                                )?;
                                batch_ax.push(
                                    K::SubClassOf(
                                        C::Class(tc.clone()),
                                        det.defs[groups[g][0]].1.clone(),
                                    ),
                                    s,
                                )?;
                                ext_held.grow(tc.as_str().len(), s)?;
                                test_classes.push(tc);
                            }
                            test_flags(batch_ax.as_slice(), &test_classes, &mut effort.runs)?
                        };
                        if let Some((flags, _held)) = result {
                            for (ti, &(u, g)) in cand_pairs.iter().enumerate() {
                                scan.step()?;
                                let unsat = flags[ti];
                                if unsat {
                                    let u_cls = node_core_rep[u].as_ref().unwrap();
                                    let dg = det.defs[groups[g][0]].0;
                                    generators.push(
                                        K::SubClassOf(
                                            C::Class(u_cls.clone()),
                                            C::Class(dg.clone()),
                                        ),
                                        s,
                                    )?;
                                    record_covered(
                                        u,
                                        g,
                                        &mut covered_clashes,
                                        &mut covered_by_u,
                                        &mut phase3_held,
                                        &mut covered_by_u_held,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }

            // Collect unique core/proxy roots from `covered_clashes` so leaf signatures
            // separate covered subtrees from uncovered ones before round 0.
            let mut cov_u_nodes: Vec<usize> = Vec::new();
            let mut cov_g_nodes: Vec<usize> = Vec::new();
            phase3_held.reserve_vec(&mut cov_u_nodes, covered_clashes.len(), s)?;
            phase3_held.reserve_vec(&mut cov_g_nodes, covered_clashes.len(), s)?;
            for &(u, g) in &covered_clashes {
                cov_u_nodes.push(u);
                cov_g_nodes.push(g);
            }
            cov_u_nodes.sort_unstable();
            cov_u_nodes.dedup();
            cov_g_nodes.sort_unstable();
            cov_g_nodes.dedup();

            let mut cov_u_idx_of: Vec<u32> = Vec::new();
            phase3_held.reserve_vec(&mut cov_u_idx_of, n_nodes, s)?;
            cov_u_idx_of.resize(n_nodes, u32::MAX);
            for (ci, &cu) in cov_u_nodes.iter().enumerate() {
                cov_u_idx_of[cu] = ci as u32;
            }
            let mut cov_g_idx_of: Vec<u32> = Vec::new();
            phase3_held.reserve_vec(&mut cov_g_idx_of, g_count, s)?;
            cov_g_idx_of.resize(g_count, u32::MAX);
            for (ci, &cg) in cov_g_nodes.iter().enumerate() {
                cov_g_idx_of[cg] = ci as u32;
            }

            let sigs_clash = |sa: &[usize], sp: &[usize]| -> bool {
                for &ia in sa {
                    if ia >= disj_nodes.len() {
                        continue;
                    }
                    let sets_a = &node_disj_sets[ia];
                    for &ip in sp {
                        if ip >= disj_nodes.len() || ia == ip {
                            continue;
                        }
                        if shares_sorted_u32(sets_a, &node_disj_sets[ip]) {
                            return true;
                        }
                    }
                }
                false
            };

            let mut core_sigs: Vec<Vec<usize>> = Vec::new();
            phase3_held.reserve_vec(&mut core_sigs, n_nodes, s)?;
            core_sigs.resize_with(n_nodes, Vec::new);
            for (x, sig) in core_sigs.iter_mut().enumerate().take(n_nodes) {
                if !s.spend(1 + plus_rows.above[x].len())? {
                    return Ok(None);
                }
                for anc in std::iter::once(x as u32).chain(plus_rows.above[x].iter().copied()) {
                    let a = anc as usize;
                    let di = disj_idx_of[a];
                    if di != u32::MAX {
                        phase3_held.push_vec(sig, di as usize, s)?;
                    }
                    let ci = cov_u_idx_of[a];
                    if ci != u32::MAX {
                        phase3_held.push_vec(sig, disj_nodes.len() + ci as usize, s)?;
                    }
                }
                sig.sort_unstable();
                sig.dedup();
            }

            let mut group_sigs: Vec<Vec<usize>> = Vec::new();
            phase3_held.reserve_vec(&mut group_sigs, g_count, s)?;
            group_sigs.resize_with(g_count, Vec::new);
            for g in 0..g_count {
                if !s.spend(1 + g_above[g].len())? {
                    return Ok(None);
                }
                let sig = &mut group_sigs[g];
                for &i in &core_sigs[group_pos_node(g)] {
                    if i < disj_nodes.len() {
                        phase3_held.push_vec(sig, i, s)?;
                    }
                }
                for anc in std::iter::once(g).chain(g_above[g].iter().copied()) {
                    let ci = cov_g_idx_of[anc];
                    if ci != u32::MAX {
                        phase3_held.push_vec(sig, disj_nodes.len() + ci as usize, s)?;
                    }
                }
                sig.sort_unstable();
                sig.dedup();
            }

            let bucket_covered =
                |ab: &[usize], pb: &[usize], by_u: &FxHashMap<usize, Vec<usize>>| -> bool {
                    if ab.is_empty() || pb.is_empty() {
                        return true;
                    }
                    if by_u.is_empty() {
                        return false;
                    }
                    ab.iter()
                        .all(|&a| pb.iter().all(|&g| is_covered_clash(a, g, by_u)))
                };

            // Include every node/group that has no child sharing its exact disjointness
            // signature so every non-disjoint `(a, g)` has a tested leaf pair below it.
            let mut core_leaves: Vec<usize> = Vec::new();
            for &x in &active_core_nodes {
                if !s.spend(1 + core_children[x].len())? {
                    return Ok(None);
                }
                if !core_children[x]
                    .iter()
                    .any(|&c| core_sigs[c] == core_sigs[x])
                {
                    phase3_held.push_vec(&mut core_leaves, x, s)?;
                }
            }
            let mut proxy_leaves: Vec<usize> = Vec::new();
            for g in 0..g_count {
                if !s.spend(1 + proxy_children[g].len())? {
                    return Ok(None);
                }
                if !proxy_children[g]
                    .iter()
                    .any(|&gc| group_sigs[gc] == group_sigs[g])
                {
                    phase3_held.push_vec(&mut proxy_leaves, g, s)?;
                }
            }

            // Helper: split leaves into internally consistent buckets using batched Horn
            // checks in `O_core` (no proxy automata!). Group first by `(disj_sig, func_sig)`
            // so functional-role disjointness separates cleanly in round 0.
            let make_consistent_buckets = |leaves: &[usize],
                                           is_proxy: bool,
                                           runs: &mut usize|
             -> Result<Option<Buckets<'m>>, Error> {
                let mut out_held = Held::new(meter);
                let mut pending_held = Held::new(meter);
                let mut pending: Vec<Vec<usize>> = Vec::new();
                {
                    let mut by_sig: BTreeMap<(&[usize], &[u32]), Vec<usize>> = BTreeMap::new();
                    let mut map_held = Held::new(meter);
                    for &x in leaves {
                        if !s.spend(1)? {
                            return Ok(None);
                        }
                        let key = if is_proxy {
                            (
                                group_sigs[x].as_slice(),
                                func_sigs[group_pos_node(x)].as_slice(),
                            )
                        } else {
                            (core_sigs[x].as_slice(), func_sigs[x].as_slice())
                        };
                        let entry = match by_sig.entry(key) {
                            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                            std::collections::btree_map::Entry::Vacant(e) => {
                                map_held.grow(
                                    (size_of::<(&[usize], &[u32])>() + size_of::<Vec<usize>>())
                                        .saturating_mul(2),
                                    s,
                                )?;
                                e.insert(Vec::new())
                            }
                        };
                        map_held.push_vec(entry, x, s)?;
                    }
                    pending_held.reserve_vec(&mut pending, by_sig.len(), s)?;
                    for b in by_sig.into_values() {
                        map_held.transfer(vec_bytes(&b), &mut pending_held.bytes);
                        pending.push(b);
                    }
                }
                let mut consistent_buckets: Vec<Vec<usize>> = Vec::new();
                for _round in 0..MAX_GROUP_ROUNDS {
                    if pending.is_empty() {
                        break;
                    }
                    let mut to_test: Vec<Vec<usize>> = Vec::new();
                    let mut to_test_held = Held::new(meter);
                    for b in pending.drain(..) {
                        let bb = vec_bytes(&b);
                        if b.len() <= 1 {
                            if !b.is_empty() {
                                pending_held.transfer(bb, &mut out_held.bytes);
                                out_held.push_vec(&mut consistent_buckets, b, s)?;
                            }
                        } else {
                            pending_held.transfer(bb, &mut to_test_held.bytes);
                            to_test_held.push_vec(&mut to_test, b, s)?;
                        }
                    }
                    if to_test.is_empty() {
                        break;
                    }
                    if to_test.len() > MAX_BATCH_TESTS {
                        return Ok(None);
                    }
                    if let Some(core) = &core_live
                        && let Some((flags, _held)) = core.run_core_queries(
                            to_test.iter().map(|b| {
                                if is_proxy {
                                    (&[][..], b.as_slice())
                                } else {
                                    (b.as_slice(), &[][..])
                                }
                            }),
                            None,
                            session,
                            retained,
                            s,
                            runs,
                        )?
                    {
                        if !absorb_results(
                            (to_test, to_test_held),
                            |i| flags.get(i).copied(),
                            (&mut consistent_buckets, &mut out_held),
                            (&mut pending, &mut pending_held),
                            s,
                        )? {
                            return Ok(None);
                        }
                        continue;
                    }
                    let mut batch_ax = MeteredAxioms::new(meter);
                    let mut test_classes: Vec<Class> = Vec::new();
                    let mut tc_held = Held::new(meter);
                    tc_held.reserve_vec(&mut test_classes, to_test.len(), s)?;
                    for (bi, bucket) in to_test.iter().enumerate() {
                        let tc = Class::new(format!("{TEST_PREFIX}b{bi}"));
                        for &x in bucket {
                            let rhs = if is_proxy {
                                det.defs[groups[x][0]].1.clone()
                            } else {
                                C::Class(node_core_rep[x].clone().unwrap())
                            };
                            batch_ax.push(K::SubClassOf(C::Class(tc.clone()), rhs), s)?;
                        }
                        tc_held.grow(tc.as_str().len(), s)?;
                        test_classes.push(tc);
                    }
                    let batch_run = test_batch(batch_ax.as_slice(), runs)?;
                    drop(batch_ax);
                    let Some((b_live, true, b_tax, b_tax_held, _, _)) = batch_run else {
                        return Ok(None);
                    };
                    if !absorb_tested_buckets(
                        (to_test, to_test_held),
                        &test_classes,
                        &b_tax,
                        (&mut consistent_buckets, &mut out_held),
                        (&mut pending, &mut pending_held),
                        s,
                    )? {
                        return Ok(None);
                    }
                    drop((b_live, b_tax, b_tax_held));
                }
                if !pending.is_empty() {
                    return Ok(None);
                }
                // Compact fragmented consistent buckets (e.g. produced by 8-way splitting)
                // via up to 2 batched pairwise-merge Horn rounds within the same `core_sig`.
                if !is_proxy && consistent_buckets.len() > 8 {
                    for _merge_round in 0..2 {
                        if consistent_buckets.len() <= 8 {
                            break;
                        }
                        let mut merge_held = Held::new(meter);
                        let mut by_csig: BTreeMap<&[usize], Vec<usize>> = BTreeMap::new();
                        for (bi, b) in consistent_buckets.iter().enumerate() {
                            if bi.is_multiple_of(32) {
                                poll(limits)?;
                            }
                            let key = core_sigs[b[0]].as_slice();
                            if !by_csig.contains_key(key) {
                                merge_held.grow(2 * size_of::<(&[usize], Vec<usize>)>(), s)?;
                            }
                            merge_held.push_vec(by_csig.entry(key).or_default(), bi, s)?;
                        }
                        let mut pairs: Vec<(usize, usize)> = Vec::new();
                        let mut unpaired: Vec<usize> = Vec::new();
                        for idxs in by_csig.into_values() {
                            let mut it = idxs.into_iter();
                            while let Some(a) = it.next() {
                                if let Some(b) = it.next() {
                                    merge_held.push_vec(&mut pairs, (a, b), s)?;
                                } else {
                                    merge_held.push_vec(&mut unpaired, a, s)?;
                                }
                            }
                        }
                        if pairs.is_empty() || pairs.len() > MAX_BATCH_TESTS {
                            break;
                        }
                        let mut batch_ax = MeteredAxioms::new(meter);
                        let mut test_classes: Vec<Class> = Vec::new();
                        let mut tc_held = Held::new(meter);
                        tc_held.reserve_vec(&mut test_classes, pairs.len(), s)?;
                        for (pi, &(a, b)) in pairs.iter().enumerate() {
                            let tc = Class::new(format!("{TEST_PREFIX}m{pi}"));
                            for &x in consistent_buckets[a]
                                .iter()
                                .chain(consistent_buckets[b].iter())
                            {
                                batch_ax.push(
                                    K::SubClassOf(
                                        C::Class(tc.clone()),
                                        C::Class(node_core_rep[x].clone().unwrap()),
                                    ),
                                    s,
                                )?;
                            }
                            tc_held.grow(tc.as_str().len(), s)?;
                            test_classes.push(tc);
                        }
                        let merge_run = test_batch(batch_ax.as_slice(), runs)?;
                        drop(batch_ax);
                        let Some((m_live, true, m_tax, m_tax_held, _, _)) = merge_run else {
                            break;
                        };
                        let m_bot = m_tax.node_of_iri(crate::vocab::OWL_NOTHING);
                        let mut merged_any = false;
                        let mut poll_scan = TerminologyScan { limits, steps: 0 };
                        let mut slots = consistent_buckets;
                        let mut next_buckets = Vec::new();
                        out_held.reserve_vec(&mut next_buckets, slots.len(), s)?;
                        for (pi, (a, b)) in pairs.into_iter().enumerate() {
                            let sat_ok = m_tax
                                .node_of(&test_classes[pi])
                                .is_some_and(|nid| Some(nid) != m_bot);
                            let mut ba = std::mem::take(&mut slots[a]);
                            let bb = std::mem::take(&mut slots[b]);
                            if sat_ok {
                                merged_any = true;
                                out_held.reserve_vec(&mut ba, bb.len(), s)?;
                                let bytes = vec_bytes(&bb);
                                for v in bb {
                                    poll_scan.step()?;
                                    ba.push(v);
                                }
                                out_held.release(bytes);
                                next_buckets.push(ba);
                            } else {
                                next_buckets.push(ba);
                                next_buckets.push(bb);
                            }
                        }
                        for u in unpaired {
                            next_buckets.push(std::mem::take(&mut slots[u]));
                        }
                        let bytes = vec_bytes(&slots);
                        drop(slots);
                        out_held.release(bytes);
                        drop((m_live, m_tax, m_tax_held));
                        consistent_buckets = next_buckets;
                        if !merged_any {
                            break;
                        }
                    }
                }
                Ok(Some((consistent_buckets, out_held)))
            };

            let mut sat_witnesses: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
            let mut global_sat: Vec<(Vec<bool>, Vec<usize>)> = Vec::new();
            let mut inv_global_sat: Vec<(Vec<bool>, Vec<bool>)> = Vec::new();
            let mut work: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
            let mut lazy_a_buckets: Option<(Vec<Vec<usize>>, Held<'m>)> = None;
            // When all proxies are existentials over one common role,
            // T ⊑ F₁ ⊓ … ⊓ Fₙ ⊓ ∃r⁻.BA tests one shared successor.
            // A consistent core bucket already witnesses every filler
            // above a member. Reuse those witnesses instead of saturating
            // the proxy buckets and then bisecting the fillers again.
            let mut scan = TerminologyScan { limits, steps: 0 };
            let mut shared_exist_prop = match det.defs[groups[0][0]].1 {
                C::ObjectSomeValuesFrom(p, _) if proxy_leaves.len() > 64 => Some(p),
                _ => None,
            };
            if let Some(prop) = shared_exist_prop {
                for group in &groups {
                    scan.step()?;
                    if !matches!(det.defs[group[0]].1, C::ObjectSomeValuesFrom(p, f)
                        if p == prop && matches!(f.as_ref(), C::Class(fc)
                            if plus_tax.node_of(fc).is_some_and(|nid|
                                nid == top || (nid != bot && node_core_rep[nid].is_some()))))
                    {
                        shared_exist_prop = None;
                        break;
                    }
                }
            }
            let inv_work_prop = shared_exist_prop.map(ObjectPropertyExpression::inverse);
            let (p_buckets, _p_buckets_held) = if shared_exist_prop.is_some() {
                let Some(ab) = make_consistent_buckets(&core_leaves, false, &mut effort.runs)?
                else {
                    return Ok(None);
                };
                let mut tmp = Held::new(meter);
                let mut owner = Vec::new();
                tmp.reserve_vec(&mut owner, n_nodes, s)?;
                for _ in 0..n_nodes {
                    scan.step()?;
                    owner.push(usize::MAX);
                }
                for (i, bucket) in ab.0.iter().enumerate() {
                    scan.step()?;
                    for &leaf in bucket {
                        scan.step()?;
                        owner[leaf] = i;
                        for &up in &plus_rows.above[leaf] {
                            scan.step()?;
                            if owner[up as usize] == usize::MAX {
                                owner[up as usize] = i;
                            }
                        }
                    }
                }
                owner[top] = ab.0.len();
                lazy_a_buckets = Some(ab);
                // Keep the proxy signature uniform: sigs_clash below
                // reads only the first member when pruning a whole pair.
                let mut by_witness = BTreeMap::new();
                let mut buckets: Vec<Vec<usize>> = Vec::new();
                let mut held = Held::new(meter);
                for &g in &proxy_leaves {
                    scan.step()?;
                    let C::ObjectSomeValuesFrom(_, f) = det.defs[groups[g][0]].1 else {
                        unreachable!()
                    };
                    let C::Class(fc) = f.as_ref() else {
                        unreachable!()
                    };
                    let witness = owner[plus_tax.node_of(fc).unwrap()];
                    if witness == usize::MAX {
                        return Ok(None);
                    }
                    let key = (witness, group_sigs[g].as_slice());
                    let at = match by_witness.entry(key) {
                        std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                        std::collections::btree_map::Entry::Vacant(e) => {
                            tmp.grow(4 * (size_of_val(&key) + size_of::<usize>()), s)?;
                            let at = buckets.len();
                            held.push_vec(&mut buckets, Vec::new(), s)?;
                            e.insert(at);
                            at
                        }
                    };
                    held.push_vec(&mut buckets[at], g, s)?;
                }
                (buckets, held)
            } else {
                let Some(buckets) = make_consistent_buckets(&proxy_leaves, true, &mut effort.runs)?
                else {
                    return Ok(None);
                };
                buckets
            };

            // Global witness sweep: for small consistent proxy buckets (`pb.len() <= 64`),
            // run Horn once on `O_core ∪ {⊤ ⊑ P_all, P_all ⊑ E_g (g ∈ pb)}`. Every core class
            // `A` that stays satisfiable is certified satisfiable against all `g ∈ pb`
            // simultaneously. Large buckets (`pb.len() > 64`) skip the `owl:Thing` sweep so
            // transitive existentials do not fan out across every core context, and instead
            // use consistent core leaf buckets (`lazy_a_buckets`, partitioned by
            // `(core_sig, func_sig)`) so links live only on the handful of bucket classes.
            for (pbi, pb) in p_buckets.iter().enumerate() {
                let sp = &group_sigs[pb[0]];
                let mut swept = false;
                if shared_exist_prop.is_none() && p_buckets.len() <= 16 && pb.len() <= 64 {
                    let p_all = Class::new(format!("{BUCKET_P_PREFIX}g{pbi}"));
                    let mut pb_ax = MeteredAxioms::with_capacity(pb.len() + 1, s)?;
                    pb_ax.push(K::SubClassOf(thing(), C::Class(p_all.clone())), s)?;
                    for &g in pb {
                        pb_ax.push(
                            K::SubClassOf(
                                C::Class(p_all.clone()),
                                det.defs[groups[g][0]].1.clone(),
                            ),
                            s,
                        )?;
                    }
                    let sweep =
                        run_horn(&det.core, &[], pb_ax.as_slice(), false, &mut effort.runs)?;
                    drop(pb_ax);
                    if let Some((pb_live, true, pb_tax, pb_tax_held, _, _)) = sweep {
                        let pb_bot = pb_tax.node_of_iri(crate::vocab::OWL_NOTHING);
                        let mut sat_bits: Vec<bool> = Vec::new();
                        phase3_held.reserve_vec(&mut sat_bits, n_nodes, s)?;
                        sat_bits.resize(n_nodes, false);
                        let mut sweep_held = Held::new(meter);
                        let mut unsat_uncovered: Vec<bool> = Vec::new();
                        sweep_held.reserve_vec(&mut unsat_uncovered, n_nodes, s)?;
                        unsat_uncovered.resize(n_nodes, false);
                        for &x in &active_core_nodes {
                            if !s.spend(1 + pb.len())? {
                                return Ok(None);
                            }
                            let a_cls = node_core_rep[x].as_ref().unwrap();
                            let ok = pb_tax.node_of(a_cls).is_some_and(|nid| Some(nid) != pb_bot);
                            if ok {
                                sat_bits[x] = true;
                            } else if !sigs_clash(&core_sigs[x], sp)
                                && !pb.iter().all(|&g| is_covered_clash(x, g, &covered_by_u))
                            {
                                unsat_uncovered[x] = true;
                            }
                        }
                        // Only drop `x` in favor of a child `c` when `c` shares `x`'s exact
                        // `core_sigs` (same pre-covered roots and disjointness classes), so an
                        // already-covered leaf never masks an uncovered ancestor.
                        let mut cand_a: Vec<usize> = Vec::new();
                        for &x in &active_core_nodes {
                            if !s.spend(1 + core_children[x].len())? {
                                return Ok(None);
                            }
                            if unsat_uncovered[x]
                                && !core_children[x]
                                    .iter()
                                    .any(|&c| unsat_uncovered[c] && core_sigs[c] == core_sigs[x])
                            {
                                sweep_held.push_vec(&mut cand_a, x, s)?;
                            }
                        }
                        drop((pb_live, pb_tax, pb_tax_held));
                        let pb_copy = copy_bucket(pb, &mut phase3_held, s)?;
                        phase3_held.push_vec(&mut global_sat, (sat_bits, pb_copy), s)?;
                        if cand_a.len() <= 256 {
                            for a in cand_a {
                                let item = (
                                    copy_bucket(&[a], &mut phase3_held, s)?,
                                    copy_bucket(pb, &mut phase3_held, s)?,
                                );
                                phase3_held.push_vec(&mut work, item, s)?;
                            }
                            swept = true;
                        } else if let Some((c_buckets, mut c_held)) =
                            make_consistent_buckets(&cand_a, false, &mut effort.runs)?
                        {
                            for cb in c_buckets {
                                let pb_copy = copy_bucket(pb, &mut phase3_held, s)?;
                                c_held.transfer(vec_bytes(&cb), &mut phase3_held.bytes);
                                phase3_held.push_vec(&mut work, (cb, pb_copy), s)?;
                            }
                            swept = true;
                        }
                    }
                }
                if !swept {
                    if lazy_a_buckets.is_none() {
                        let Some(ab) =
                            make_consistent_buckets(&core_leaves, false, &mut effort.runs)?
                        else {
                            return Ok(None);
                        };
                        lazy_a_buckets = Some(ab);
                    }
                    let a_buckets_ref = &lazy_a_buckets.as_ref().unwrap().0;
                    if let Some(inv_prop) = &inv_work_prop
                        && pb.len() > 64
                        && p_buckets.len() <= 16
                    {
                        let mut inv_held = Held::new(meter);
                        // Inverse global witness sweep: for each consistent core bucket `ab`,
                        // one Horn run on `O_core ∪ {A_b ⊑ a (a ∈ ab), ⊤ ⊑ ∃r⁻.A_b}` certifies
                        // every satisfiable filler `X_g` (and all ancestors of `ab` and `g`)
                        // simultaneously, leaving only the small set of unsatisfiable fillers
                        // to isolate in `work`.
                        let mut eligible_abs = Vec::new();
                        for (abi, ab) in a_buckets_ref.iter().enumerate() {
                            if !s.spend_with_poll_interval(1, 32)? {
                                return Ok(None);
                            }
                            if !sigs_clash(&core_sigs[ab[0]], sp) {
                                inv_held.push_vec(&mut eligible_abs, abi, s)?;
                            }
                        }
                        let do_inv_sweep = eligible_abs.len() <= 16;
                        for abi in eligible_abs {
                            if !s.spend_with_poll_interval(1, 32)? {
                                return Ok(None);
                            }
                            let sweep = if do_inv_sweep {
                                let ab = &a_buckets_ref[abi];
                                let a_all = Class::new(format!("{BUCKET_A_PREFIX}g{pbi}_{abi}"));
                                let mut sw_ax = MeteredAxioms::with_capacity(ab.len() + 2, s)?;
                                if ab.len() == 1 {
                                    sw_ax.push(
                                        K::SubClassOf(
                                            thing(),
                                            C::ObjectSomeValuesFrom(
                                                inv_prop.clone(),
                                                Box::new(C::Class(
                                                    node_core_rep[ab[0]].clone().unwrap(),
                                                )),
                                            ),
                                        ),
                                        s,
                                    )?;
                                } else {
                                    for &x in ab {
                                        if !s.spend_with_poll_interval(1, 32)? {
                                            return Ok(None);
                                        }
                                        sw_ax.push(
                                            K::SubClassOf(
                                                C::Class(a_all.clone()),
                                                C::Class(node_core_rep[x].clone().unwrap()),
                                            ),
                                            s,
                                        )?;
                                    }
                                    sw_ax.push(
                                        K::SubClassOf(
                                            thing(),
                                            C::ObjectSomeValuesFrom(
                                                inv_prop.clone(),
                                                Box::new(C::Class(a_all)),
                                            ),
                                        ),
                                        s,
                                    )?;
                                }
                                let sweep = run_horn(
                                    &det.core,
                                    &[],
                                    sw_ax.as_slice(),
                                    false,
                                    &mut effort.runs,
                                )?;
                                drop(sw_ax);
                                sweep
                            } else {
                                None
                            };
                            let ab = &a_buckets_ref[abi];
                            if let Some((sw_tax, sw_tax_held)) = sweep.and_then(sweep_taxonomy) {
                                let sw_bot = sw_tax.node_of_iri(crate::vocab::OWL_NOTHING);
                                let mut a_anc_bits: Vec<bool> = Vec::new();
                                phase3_held.reserve_vec(&mut a_anc_bits, n_nodes, s)?;
                                a_anc_bits.resize(n_nodes, false);
                                for &al in ab {
                                    if !s.spend(1 + plus_rows.above[al].len())? {
                                        return Ok(None);
                                    }
                                    a_anc_bits[al] = true;
                                    for &anc in &plus_rows.above[al] {
                                        scan.step()?;
                                        a_anc_bits[anc as usize] = true;
                                    }
                                }
                                let mut g_sat_bits: Vec<bool> = Vec::new();
                                phase3_held.reserve_vec(&mut g_sat_bits, g_count, s)?;
                                g_sat_bits.resize(g_count, false);
                                let mut remaining = Vec::new();
                                for &g in pb {
                                    scan.step()?;
                                    let C::ObjectSomeValuesFrom(_, f) = det.defs[groups[g][0]].1
                                    else {
                                        unreachable!()
                                    };
                                    let C::Class(fc) = f.as_ref() else {
                                        unreachable!()
                                    };
                                    if sw_tax.node_of(fc).is_some_and(|id| Some(id) != sw_bot) {
                                        g_sat_bits[g] = true;
                                        for &gp in &g_above[g] {
                                            scan.step()?;
                                            g_sat_bits[gp] = true;
                                        }
                                    } else {
                                        phase3_held.push_vec(&mut remaining, g, s)?;
                                    }
                                }
                                drop((sw_tax, sw_tax_held));
                                phase3_held.push_vec(
                                    &mut inv_global_sat,
                                    (a_anc_bits, g_sat_bits),
                                    s,
                                )?;
                                if !bucket_covered(ab, &remaining, &covered_by_u) {
                                    phase3_held.grow(vec_bytes(ab), s)?;
                                    phase3_held.push_vec(&mut work, (ab.clone(), remaining), s)?;
                                }
                            } else if !bucket_covered(ab, pb, &covered_by_u) {
                                phase3_held.grow(vec_bytes(ab).saturating_add(vec_bytes(pb)), s)?;
                                phase3_held.push_vec(&mut work, (ab.clone(), pb.clone()), s)?;
                            }
                        }
                        continue;
                    }
                    for ab in a_buckets_ref {
                        let sa = &core_sigs[ab[0]];
                        if sigs_clash(sa, sp) || bucket_covered(ab, pb, &covered_by_u) {
                            continue;
                        }
                        let item = (
                            copy_bucket(ab, &mut phase3_held, s)?,
                            copy_bucket(pb, &mut phase3_held, s)?,
                        );
                        phase3_held.push_vec(&mut work, item, s)?;
                    }
                }
            }

            const MAX_SAT_WITNESSES: usize = 256;
            let is_certified_sat =
                |a: usize, g: usize, wits: &[(Vec<usize>, Vec<usize>)]| -> bool {
                    global_sat.iter().any(|(sat_bits, ps_)| {
                        sat_bits[a] && ps_.iter().any(|&gl| group_under(gl, g))
                    }) || inv_global_sat
                        .iter()
                        .any(|(a_bits, g_bits)| a_bits[a] && g_bits[g])
                        || wits.iter().any(|(a_ancs, g_ancs)| {
                            a_ancs.binary_search(&a).is_ok() && g_ancs.binary_search(&g).is_ok()
                        })
                };

            let mut queued_singletons: BTreeSet<(usize, usize)> = BTreeSet::new();
            let mut climb_work: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
            let mut deferred_work: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
            let mut escape_visited_a: Vec<u32> = Vec::new();
            let mut escape_visited_p: Vec<u32> = Vec::new();
            phase3_held.reserve_vec(&mut escape_visited_a, n_nodes, s)?;
            phase3_held.reserve_vec(&mut escape_visited_p, g_count, s)?;
            escape_visited_a.resize(n_nodes, 0u32);
            escape_visited_p.resize(g_count, 0u32);
            let mut escape_stamp_a = 0u32;
            let mut escape_stamp_p = 0u32;

            let enqueue_singleton_ancestors = |a: usize,
                                               g: usize,
                                               sat_witnesses: &[(Vec<usize>, Vec<usize>)],
                                               covered_by_u: &FxHashMap<usize, Vec<usize>>,
                                               queued_singletons: &mut BTreeSet<(usize, usize)>,
                                               climb_work: &mut Vec<(Vec<usize>, Vec<usize>)>,
                                               phase3_held: &mut Held<'m>|
             -> Result<(), Error> {
                for &ap_u32 in &plus_rows.above[a] {
                    let ap = ap_u32 as usize;
                    if ap != a
                        && ap != top
                        && ap != bot
                        && node_core_rep[ap].is_some()
                        && !is_certified_sat(ap, g, sat_witnesses)
                        && !is_covered_clash(ap, g, covered_by_u)
                        && !queued_singletons.contains(&(ap, g))
                    {
                        phase3_held.grow(size_of::<(usize, usize)>().saturating_mul(2), s)?;
                        queued_singletons.insert((ap, g));
                        phase3_held.grow(2 * size_of::<usize>(), s)?;
                        let item = (vec![ap], vec![g]);
                        phase3_held.push_vec(climb_work, item, s)?;
                    }
                }
                for &gp in &g_above[g] {
                    if !is_certified_sat(a, gp, sat_witnesses)
                        && !is_covered_clash(a, gp, covered_by_u)
                        && !queued_singletons.contains(&(a, gp))
                    {
                        phase3_held.grow(size_of::<(usize, usize)>().saturating_mul(2), s)?;
                        queued_singletons.insert((a, gp));
                        phase3_held.grow(2 * size_of::<usize>(), s)?;
                        let item = (vec![a], vec![gp]);
                        phase3_held.push_vec(climb_work, item, s)?;
                    }
                }
                Ok(())
            };

            let mut prune_by_clash = |items: &mut Vec<(Vec<usize>, Vec<usize>)>,
                                      u: usize,
                                      cg: usize,
                                      sat_witnesses: &[(Vec<usize>, Vec<usize>)],
                                      covered_by_u: &FxHashMap<usize, Vec<usize>>,
                                      phase3_held: &mut Held<'m>|
             -> Result<bool, Error> {
                #[cfg(test)]
                if TEST_EXHAUST_PRUNE_WORK.with(Cell::get) {
                    s.work.set(ROW_WORK);
                }
                let prev = std::mem::take(items);
                let mut previous = Held::new(meter);
                phase3_held.transfer(vec_bytes(&prev), &mut previous.bytes);
                let mut scan = TerminologyScan { limits, steps: 0 };
                for (ab, pb) in prev {
                    if !s.spend(1 + ab.len() + pb.len())? {
                        return Ok(false);
                    }
                    let mut parts = Held::new(meter);
                    let Some((ab_in, ab_out)) = split_if_covered(
                        &ab,
                        |a| plus_rows.has(a as u32, u as u32),
                        &mut parts,
                        &mut scan,
                        s,
                    )?
                    else {
                        phase3_held.push_vec(items, (ab, pb), s)?;
                        continue;
                    };
                    let Some((pb_in, pb_out)) =
                        split_if_covered(&pb, |g| group_under(g, cg), &mut parts, &mut scan, s)?
                    else {
                        phase3_held.push_vec(items, (ab, pb), s)?;
                        continue;
                    };
                    let bytes = vec_bytes(&ab);
                    drop(ab);
                    phase3_held.release(bytes);
                    // The uncovered rectangles are ab_out × pb and ab_in × pb_out.
                    if ab_out.is_empty() {
                        let bytes = vec_bytes(&pb);
                        drop(pb);
                        phase3_held.release(bytes);
                    } else {
                        parts.transfer(vec_bytes(&ab_out), &mut phase3_held.bytes);
                        phase3_held.push_vec(items, (ab_out, pb), s)?;
                    }
                    if !pb_out.is_empty() {
                        let ab_copy = copy_bucket(&ab_in, phase3_held, s)?;
                        parts.transfer(vec_bytes(&pb_out), &mut phase3_held.bytes);
                        phase3_held.push_vec(items, (ab_copy, pb_out), s)?;
                    }
                    // Preserve any multi-parent core ancestors of `ab_in` not covered by `u`
                    // (and proxy ancestors of `pb_in` not covered by `cg`) so pruning a
                    // multi-parent node never strands an uncovered ancestor branch.
                    escape_stamp_a = escape_stamp_a.wrapping_add(1);
                    if escape_stamp_a == 0 {
                        escape_visited_a.fill(0);
                        escape_stamp_a = 1;
                    }
                    let mut estack_a: Vec<usize> = Vec::new();
                    for &a in &ab_in {
                        if a != u && escape_visited_a[a] != escape_stamp_a {
                            escape_visited_a[a] = escape_stamp_a;
                            parts.push_vec(&mut estack_a, a, s)?;
                        }
                    }
                    let mut escaped_a: Vec<usize> = Vec::new();
                    while let Some(cur) = estack_a.pop() {
                        for &p in &core_parents[cur] {
                            if p == u || escape_visited_a[p] == escape_stamp_a {
                                continue;
                            }
                            escape_visited_a[p] = escape_stamp_a;
                            if plus_rows.has(p as u32, u as u32) {
                                parts.push_vec(&mut estack_a, p, s)?;
                            } else if !pb_in.iter().all(|&g| {
                                is_certified_sat(p, g, sat_witnesses)
                                    || is_covered_clash(p, g, covered_by_u)
                            }) {
                                parts.push_vec(&mut escaped_a, p, s)?;
                            }
                        }
                    }
                    if !escaped_a.is_empty() {
                        scan.sort_unique(&mut escaped_a)?;
                        let pb_copy = copy_bucket(&pb_in, phase3_held, s)?;
                        parts.transfer(vec_bytes(&escaped_a), &mut phase3_held.bytes);
                        phase3_held.push_vec(items, (escaped_a, pb_copy), s)?;
                    }

                    escape_stamp_p = escape_stamp_p.wrapping_add(1);
                    if escape_stamp_p == 0 {
                        escape_visited_p.fill(0);
                        escape_stamp_p = 1;
                    }
                    let mut estack_p: Vec<usize> = Vec::new();
                    for &g in &pb_in {
                        if g != cg && escape_visited_p[g] != escape_stamp_p {
                            escape_visited_p[g] = escape_stamp_p;
                            parts.push_vec(&mut estack_p, g, s)?;
                        }
                    }
                    let mut escaped_p: Vec<usize> = Vec::new();
                    while let Some(cur) = estack_p.pop() {
                        for &gp in &proxy_parents[cur] {
                            if gp == cg || escape_visited_p[gp] == escape_stamp_p {
                                continue;
                            }
                            escape_visited_p[gp] = escape_stamp_p;
                            if group_under(gp, cg) {
                                parts.push_vec(&mut estack_p, gp, s)?;
                            } else if !ab_in.iter().all(|&a| {
                                is_certified_sat(a, gp, sat_witnesses)
                                    || is_covered_clash(a, gp, covered_by_u)
                            }) {
                                parts.push_vec(&mut escaped_p, gp, s)?;
                            }
                        }
                    }
                    if !escaped_p.is_empty() {
                        scan.sort_unique(&mut escaped_p)?;
                        parts.transfer(
                            vec_bytes(&ab_in) + vec_bytes(&escaped_p),
                            &mut phase3_held.bytes,
                        );
                        phase3_held.push_vec(items, (ab_in, escaped_p), s)?;
                    }
                }
                Ok(true)
            };

            for _round in 0..MAX_GROUP_ROUNDS {
                // Fill one Horn batch up to capacity from `climb_work` (highest priority),
                // then `work`, then `deferred_work`, so climb singletons never waste a full
                // Horn saturation on a handful of test classes.
                let mut round_held = Held::new(meter);
                let mut assemble_held = Held::new(meter);
                let mut batch: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
                let mut bucket_ax_est = 0usize;
                let max_batch_tests = if core_live.is_some() {
                    CORE_BATCH_TESTS
                } else {
                    MAX_BATCH_TESTS
                };
                let max_bucket_ax = if core_live.is_some() {
                    if inv_work_prop.is_some() {
                        524_288usize
                    } else {
                        65_536usize
                    }
                } else if inv_work_prop.is_some() {
                    131_072usize
                } else {
                    16_384usize
                };
                let mut seen_a: BTreeSet<Vec<usize>> = BTreeSet::new();
                let mut seen_p: BTreeSet<Vec<usize>> = BTreeSet::new();
                let mut seen_pair: BTreeSet<(Vec<usize>, Vec<usize>)> = BTreeSet::new();
                let mut skipped_covered_singletons: Vec<(usize, usize)> = Vec::new();
                for queue in [&mut climb_work, &mut work, &mut deferred_work] {
                    if queue.is_empty() {
                        continue;
                    }
                    let mut consumed = 0;
                    for item in queue.iter_mut() {
                        scan.step()?;
                        let bytes = vec_bytes(&item.0) + vec_bytes(&item.1);
                        if item.0.len() == 1
                            && item.1.len() == 1
                            && is_covered_clash(item.0[0], item.1[0], &covered_by_u)
                        {
                            assemble_held.push_vec(
                                &mut skipped_covered_singletons,
                                (item.0[0], item.1[0]),
                                s,
                            )?;
                            phase3_held.transfer(bytes, &mut round_held.bytes);
                            consumed += 1;
                            continue;
                        }
                        if seen_pair.contains(item) {
                            phase3_held.transfer(bytes, &mut round_held.bytes);
                            consumed += 1;
                            continue;
                        }
                        let extra_a = if item.0.len() > 1 && !seen_a.contains(&item.0) {
                            item.0.len()
                        } else {
                            0
                        };
                        let extra_p = if item.1.len() > 1 && !seen_p.contains(&item.1) {
                            item.1.len()
                        } else {
                            0
                        };
                        if !batch.is_empty()
                            && (batch.len() >= max_batch_tests
                                || bucket_ax_est + extra_a + extra_p > max_bucket_ax)
                        {
                            break;
                        }
                        assemble_held.grow(
                            size_of::<(Vec<usize>, Vec<usize>)>()
                                .saturating_mul(2)
                                .saturating_add(vec_bytes(&item.0))
                                .saturating_add(vec_bytes(&item.1)),
                            s,
                        )?;
                        seen_pair.insert(item.clone());
                        if item.0.len() > 1 && !seen_a.contains(&item.0) {
                            assemble_held.grow(
                                size_of::<Vec<usize>>()
                                    .saturating_mul(2)
                                    .saturating_add(vec_bytes(&item.0)),
                                s,
                            )?;
                            seen_a.insert(item.0.clone());
                            bucket_ax_est += item.0.len();
                        }
                        if item.1.len() > 1 && !seen_p.contains(&item.1) {
                            assemble_held.grow(
                                size_of::<Vec<usize>>()
                                    .saturating_mul(2)
                                    .saturating_add(vec_bytes(&item.1)),
                                s,
                            )?;
                            seen_p.insert(item.1.clone());
                            bucket_ax_est += item.1.len();
                        }
                        phase3_held.transfer(bytes, &mut round_held.bytes);
                        round_held.push_vec(&mut batch, std::mem::take(item), s)?;
                        consumed += 1;
                    }
                    queue.drain(..consumed);
                }
                for (a, g) in skipped_covered_singletons {
                    enqueue_singleton_ancestors(
                        a,
                        g,
                        &sat_witnesses,
                        &covered_by_u,
                        &mut queued_singletons,
                        &mut climb_work,
                        &mut phase3_held,
                    )?;
                }
                if batch.is_empty() {
                    if !climb_work.is_empty() {
                        continue;
                    }
                    break;
                }
                let fast = if let Some(core) = &core_live {
                    core.run_core_queries(
                        batch.iter().map(|(a, p)| (a.as_slice(), p.as_slice())),
                        inv_work_prop.as_ref(),
                        session,
                        retained,
                        s,
                        &mut effort.runs,
                    )?
                } else {
                    None
                };
                let (flags, _flags_held) = if let Some(result) = fast {
                    result
                } else {
                    let mut a_map: FxHashMap<&[usize], usize> = FxHashMap::default();
                    let mut p_map: FxHashMap<&[usize], usize> = FxHashMap::default();
                    let mut a_list: Vec<&[usize]> = Vec::new();
                    let mut p_list: Vec<&[usize]> = Vec::new();
                    let mut pair_ids: Vec<(usize, usize)> = Vec::new();
                    assemble_held.reserve_vec(&mut pair_ids, batch.len(), s)?;
                    for (ab, pb) in &batch {
                        scan.step()?;
                        let ab_slice = ab.as_slice();
                        let pb_slice = pb.as_slice();
                        let ai = match a_map.get(ab_slice) {
                            Some(&id) => id,
                            None => {
                                let id = a_list.len();

                                assemble_held.push_vec(&mut a_list, ab_slice, s)?;
                                *assemble_held.map_entry(&mut a_map, ab_slice, s)? = id;
                                id
                            }
                        };
                        let pi = match p_map.get(pb_slice) {
                            Some(&id) => id,
                            None => {
                                let id = p_list.len();

                                assemble_held.push_vec(&mut p_list, pb_slice, s)?;
                                *assemble_held.map_entry(&mut p_map, pb_slice, s)? = id;
                                id
                            }
                        };
                        pair_ids.push((ai, pi));
                    }

                    let mut batch_ax = MeteredAxioms::new(meter);
                    for (ai, ab) in a_list.iter().enumerate() {
                        if ab.len() > 1 {
                            let bc = Class::new(format!("{BUCKET_A_PREFIX}{ai}"));
                            for &x in *ab {
                                scan.step()?;
                                batch_ax.push(
                                    K::SubClassOf(
                                        C::Class(bc.clone()),
                                        C::Class(node_core_rep[x].clone().unwrap()),
                                    ),
                                    s,
                                )?;
                            }
                        }
                    }
                    for (pi, pb) in p_list.iter().enumerate() {
                        if pb.len() > 1 {
                            let bc = Class::new(format!("{BUCKET_P_PREFIX}{pi}"));
                            for &g in *pb {
                                scan.step()?;
                                let rhs = if inv_work_prop.is_some() {
                                    let C::ObjectSomeValuesFrom(_, filler) =
                                        det.defs[groups[g][0]].1
                                    else {
                                        unreachable!()
                                    };
                                    filler.as_ref().clone()
                                } else {
                                    det.defs[groups[g][0]].1.clone()
                                };
                                batch_ax.push(K::SubClassOf(C::Class(bc.clone()), rhs), s)?;
                            }
                        }
                    }
                    let mut test_classes: Vec<Class> = Vec::new();
                    round_held.reserve_vec(&mut test_classes, pair_ids.len(), s)?;
                    for (ti, &(ai, pi)) in pair_ids.iter().enumerate() {
                        scan.step()?;
                        let tc = Class::new(format!("{TEST_PREFIX}p{ti}"));
                        let a_cls = if a_list[ai].len() == 1 {
                            node_core_rep[a_list[ai][0]].clone().unwrap()
                        } else {
                            Class::new(format!("{BUCKET_A_PREFIX}{ai}"))
                        };
                        let (ax1, ax2) = if let Some(inv_prop) = &inv_work_prop {
                            let f_rhs = if p_list[pi].len() == 1 {
                                let C::ObjectSomeValuesFrom(_, filler) =
                                    det.defs[groups[p_list[pi][0]][0]].1
                                else {
                                    unreachable!()
                                };
                                filler.as_ref().clone()
                            } else {
                                C::Class(Class::new(format!("{BUCKET_P_PREFIX}{pi}")))
                            };
                            (
                                K::SubClassOf(C::Class(tc.clone()), f_rhs),
                                K::SubClassOf(
                                    C::Class(tc.clone()),
                                    C::ObjectSomeValuesFrom(
                                        inv_prop.clone(),
                                        Box::new(C::Class(a_cls)),
                                    ),
                                ),
                            )
                        } else {
                            let p_rhs = if p_list[pi].len() == 1 {
                                det.defs[groups[p_list[pi][0]][0]].1.clone()
                            } else {
                                C::Class(Class::new(format!("{BUCKET_P_PREFIX}{pi}")))
                            };
                            (
                                K::SubClassOf(C::Class(tc.clone()), C::Class(a_cls)),
                                K::SubClassOf(C::Class(tc.clone()), p_rhs),
                            )
                        };
                        batch_ax.push(ax1, s)?;
                        batch_ax.push(ax2, s)?;
                        round_held.grow(tc.as_str().len(), s)?;
                        test_classes.push(tc);
                    }
                    let Some(result) =
                        test_flags(batch_ax.as_slice(), &test_classes, &mut effort.runs)?
                    else {
                        return Ok(None);
                    };
                    result
                };
                drop((seen_a, seen_p, seen_pair, assemble_held));
                let mut unsat_items: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
                for (ti, (ab, pb)) in batch.into_iter().enumerate() {
                    scan.step()?;
                    let sat_ok = !flags[ti];
                    if sat_ok {
                        if sat_witnesses.len() < MAX_SAT_WITNESSES
                            && (ab.len() >= 4 || pb.len() >= 4 || sat_witnesses.len() < 64)
                        {
                            let mut a_ancs: Vec<usize> = Vec::new();
                            for &al in &ab {
                                phase3_held.push_vec(&mut a_ancs, al, s)?;
                                phase3_held.reserve_vec(
                                    &mut a_ancs,
                                    plus_rows.above[al].len(),
                                    s,
                                )?;
                                for &x in &plus_rows.above[al] {
                                    scan.step()?;
                                    a_ancs.push(x as usize);
                                }
                            }
                            scan.sort_unique(&mut a_ancs)?;
                            let mut g_ancs: Vec<usize> = Vec::new();
                            for &gl in &pb {
                                phase3_held.push_vec(&mut g_ancs, gl, s)?;
                                phase3_held.reserve_vec(&mut g_ancs, g_above[gl].len(), s)?;
                                for &x in &g_above[gl] {
                                    scan.step()?;
                                    g_ancs.push(x);
                                }
                            }
                            scan.sort_unique(&mut g_ancs)?;
                            phase3_held.push_vec(&mut sat_witnesses, (a_ancs, g_ancs), s)?;
                        }
                        let bytes = vec_bytes(&ab) + vec_bytes(&pb);
                        drop((ab, pb));
                        round_held.release(bytes);
                    } else {
                        round_held.push_vec(&mut unsat_items, (ab, pb), s)?;
                    }
                }

                // Process singletons highest-in-DAG first (fewest ancestors first), then
                // smallest non-singleton buckets first so maximal clashes are found and
                // pruned before large buckets fragment.
                let rank = |(ab, pb): &(Vec<usize>, Vec<usize>)| {
                    if ab.len() == 1 && pb.len() == 1 {
                        (
                            0usize,
                            plus_rows.above[ab[0]].len() + g_above[pb[0]].len(),
                            ab[0],
                            pb[0],
                        )
                    } else {
                        (
                            1usize,
                            ab.len().saturating_mul(pb.len()),
                            ab.len(),
                            pb.len(),
                        )
                    }
                };
                dl_rules::sort_polled_by(&mut unsat_items, |a, b| rank(a) < rank(b), &mut |_| {
                    scan.step()
                })?;
                let mut new_clashes: Vec<(usize, usize)> = Vec::new();
                let mut large_pb = false;
                if inv_work_prop.is_none() {
                    for (_, pb) in &unsat_items {
                        scan.step()?;
                        if pb.len() > 512 {
                            large_pb = true;
                            break;
                        }
                    }
                }
                let mut split_budget = if large_pb {
                    1usize
                } else if inv_work_prop.is_some() {
                    512usize
                } else {
                    8usize
                };
                for (ab, pb) in unsat_items {
                    scan.step()?;
                    let bytes = vec_bytes(&ab) + vec_bytes(&pb);
                    if ab.len() == 1 && pb.len() == 1 {
                        let (a, g) = (ab[0], pb[0]);
                        if !is_covered_clash(a, g, &covered_by_u) {
                            let a_cls = node_core_rep[a].clone().unwrap();
                            let d_cls = det.defs[groups[g][0]].0.clone();
                            generators.push(K::SubClassOf(C::Class(a_cls), C::Class(d_cls)), s)?;
                            record_covered(
                                a,
                                g,
                                &mut covered_clashes,
                                &mut covered_by_u,
                                &mut phase3_held,
                                &mut covered_by_u_held,
                            )?;
                            round_held.push_vec(&mut new_clashes, (a, g), s)?;
                        }
                        // Climb all uncovered, uncertified core ancestors of `a` (with `g`)
                        // and proxy ancestors of `g` (with `a`) in one batch.
                        enqueue_singleton_ancestors(
                            a,
                            g,
                            &sat_witnesses,
                            &covered_by_u,
                            &mut queued_singletons,
                            &mut climb_work,
                            &mut phase3_held,
                        )?;
                    } else if split_budget == 0 {
                        round_held.transfer(bytes, &mut phase3_held.bytes);
                        phase3_held.push_vec(&mut deferred_work, (ab, pb), s)?;
                        continue;
                    } else if ab.len() > 1 && (inv_work_prop.is_none() || pb.len() == 1) {
                        split_budget -= 1;
                        // Split the conjunction at the test root first. The other
                        // bucket stays shared by all tests as a successor. In the
                        // inverse encoding the root is the filler bucket instead.
                        let ways = if pb.len() > 512 && inv_work_prop.is_none() {
                            4
                        } else if ab.len() >= 32
                            && work.len() < if core_live.is_some() { 1024 } else { 512 }
                        {
                            8
                        } else if ab.len() >= 8
                            && work.len() < if core_live.is_some() { 4096 } else { 1024 }
                        {
                            4
                        } else {
                            2
                        };
                        let chunk = ab.len().div_ceil(ways);
                        for part in ab.chunks(chunk) {
                            let item = (
                                copy_bucket(part, &mut phase3_held, s)?,
                                copy_bucket(&pb, &mut phase3_held, s)?,
                            );
                            phase3_held.push_vec(&mut work, item, s)?;
                        }
                    } else {
                        split_budget -= 1;
                        let ways = if pb.len() > 512 && inv_work_prop.is_none() {
                            4
                        } else if pb.len() >= 32
                            && work.len() < if core_live.is_some() { 1024 } else { 512 }
                        {
                            8
                        } else if pb.len() >= 8
                            && work.len() < if core_live.is_some() { 4096 } else { 1024 }
                        {
                            4
                        } else {
                            2
                        };
                        let chunk = pb.len().div_ceil(ways);
                        for part in pb.chunks(chunk) {
                            let item = (
                                copy_bucket(&ab, &mut phase3_held, s)?,
                                copy_bucket(part, &mut phase3_held, s)?,
                            );
                            phase3_held.push_vec(&mut work, item, s)?;
                        }
                    }
                    drop((ab, pb));
                    round_held.release(bytes);
                }
                for (u, cg) in new_clashes {
                    if !prune_by_clash(
                        &mut work,
                        u,
                        cg,
                        &sat_witnesses,
                        &covered_by_u,
                        &mut phase3_held,
                    )? || !prune_by_clash(
                        &mut deferred_work,
                        u,
                        cg,
                        &sat_witnesses,
                        &covered_by_u,
                        &mut phase3_held,
                    )? || !prune_by_clash(
                        &mut climb_work,
                        u,
                        cg,
                        &sat_witnesses,
                        &covered_by_u,
                        &mut phase3_held,
                    )? {
                        return Ok(None);
                    }
                }
            }
            if !work.is_empty() || !climb_work.is_empty() || !deferred_work.is_empty() {
                return Ok(None);
            }
        }
    }

    drop((
        plus_rows,
        plus_rows_held,
        plus_tax,
        plus_tax_held,
        pos_node,
        pos_node_held,
        func_sigs,
        func_held,
        node_core_rep,
        active_defs,
        groups,
        def_to_group,
        g_above,
        proxy_parents,
        proxy_children,
        phase2_held,
    ));

    // Phase 4: final pure-Horn classification of O_core + exact named generators.
    generators.sort_and_dedup(limits)?;
    let Some((ans_live, true, tax, tax_held, stats, with)) = run_horn(
        &det.core,
        generators.as_slice(),
        &[],
        false,
        &mut effort.runs,
    )?
    else {
        return Ok(None);
    };
    drop(generators);
    drop(det);
    finish(sat, ans_live, true, tax, tax_held, stats, with)
}

/// Attempts to compute exact `(def_unsat, e_above_def)` directly from the positive-only
/// saturation `O_pos = O_core ∪ {P_i^+ ⊑ ∃r_i.X_i} ∪ {X_i ⊓ S_1 ⊑ S_2}` without introducing
/// `E_i ⊑ P_i^-` automata. Returns `Ok(None)` to fall back to the general `O_1` path whenever
/// any soundness precondition is not met.
#[allow(clippy::too_many_arguments)]
fn try_fast_existential_preorder<'m>(
    pos_sat: &Saturation,
    pos_tax: &Taxonomy,
    pos_stats: &Stats,
    det: &Detected<'_, '_>,
    specs: &[(&ObjectPropertyExpression, &Class)],
    s: &Scratch<'m>,
    limits: &Limits,
) -> Result<Option<PreorderData<'m>>, Error> {
    if pos_stats.horn_deferred {
        return Ok(None);
    }
    let Some(ix) = pos_sat.index.as_ref() else {
        return Ok(None);
    };
    let Some(bot) = pos_tax.node_of_iri(crate::vocab::OWL_NOTHING) else {
        return Ok(None);
    };
    let roles = &ix.roles;
    let role_of = |prop: &ObjectPropertyExpression| -> Option<Role> {
        match prop {
            ObjectPropertyExpression::Property(p) => {
                pos_sat.interner.role_id(&RoleName::Object(p.clone()))
            }
            ObjectPropertyExpression::InverseOf(p) => pos_sat
                .interner
                .role_id(&RoleName::Inverse(p.clone()))
                .or_else(|| {
                    let r = pos_sat.interner.role_id(&RoleName::Object(p.clone()))?;
                    roles.inv(r)
                }),
        }
    };

    let m = specs.len();
    let mut scratch_held = Held::new(s.meter);
    let mut def_role: Vec<Role> = Vec::new();
    let mut def_filler: Vec<Ex> = Vec::new();
    let mut pos_ex: Vec<Ex> = Vec::new();
    let mut pos_is_bot: Vec<bool> = Vec::new();
    scratch_held.reserve_vec(&mut def_role, m, s)?;
    scratch_held.reserve_vec(&mut def_filler, m, s)?;
    scratch_held.reserve_vec(&mut pos_ex, m, s)?;
    scratch_held.reserve_vec(&mut pos_is_bot, m, s)?;
    for (i, &(prop, cls)) in specs.iter().enumerate() {
        if i.is_multiple_of(256) {
            poll(limits)?;
        }
        let Some(r) = role_of(prop) else {
            return Ok(None);
        };
        let x_ex = if cls.as_str() == crate::vocab::OWL_THING {
            TOP
        } else if cls.as_str() == crate::vocab::OWL_NOTHING {
            BOTTOM
        } else {
            let Some(ex) = pos_sat.interner.class_ex(cls) else {
                return Ok(None);
            };
            // Belt-and-suspenders guard: if Horn absorption still absorbed any queried filler
            // label, decline the fast path so the general `O_1` path computes the preorder.
            if ix.horn.as_ref().is_some_and(|h| h.is(ex, HornIx::ABSORBED)) {
                return Ok(None);
            }
            ex
        };
        let pp = pos_proxy(i);
        let (Some(pex), Some(pnode)) = (pos_sat.interner.class_ex(&pp), pos_tax.node_of(&pp))
        else {
            return Ok(None);
        };
        def_role.push(r);
        def_filler.push(x_ex);
        pos_ex.push(pex);
        pos_is_bot.push(pnode == bot);
    }

    let mut unique_roles: Vec<Role> = Vec::new();
    scratch_held.reserve_vec(&mut unique_roles, m, s)?;
    unique_roles.extend_from_slice(&def_role);
    unique_roles.sort_unstable();
    unique_roles.dedup();

    let mut atmost_roles: Vec<Role> = Vec::new();
    for (i, node) in pos_sat.interner.nodes.iter().enumerate() {
        if i.is_multiple_of(512) {
            poll(limits)?;
        }
        if let Node::AtMost1(r, _) = *node {
            scratch_held.push_vec(&mut atmost_roles, r, s)?;
        }
    }
    atmost_roles.sort_unstable();
    atmost_roles.dedup();

    // Collect all role chains (including transitivity and inverse mirrors) from O_core.
    let mut all_chains: Vec<(Vec<Role>, Role)> = Vec::new();
    let mut trans_roles: BTreeSet<Role> = BTreeSet::new();
    for (i, &ax) in det.core.iter().enumerate() {
        if i.is_multiple_of(256) {
            poll(limits)?;
        }
        match ax {
            K::TransitiveObjectProperty(p) => {
                let Some(r) = role_of(p) else {
                    return Ok(None);
                };
                trans_roles.insert(r);
                scratch_held.push_vec(&mut all_chains, (vec![r, r], r), s)?;
                if let Some(inv) = roles.inv(r) {
                    trans_roles.insert(inv);
                    scratch_held.push_vec(&mut all_chains, (vec![inv, inv], inv), s)?;
                }
            }
            K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), sup) => {
                let mut ops: Vec<Role> = Vec::new();
                scratch_held.reserve_vec(&mut ops, ps.len(), s)?;
                for p in ps {
                    let Some(r) = role_of(p) else {
                        return Ok(None);
                    };
                    ops.push(r);
                }
                let Some(sup_r) = role_of(sup) else {
                    return Ok(None);
                };
                let mirror: Option<Vec<Role>> = ops.iter().rev().map(|&o| roles.inv(o)).collect();
                if let (Some(m_ops), Some(m_sup)) = (mirror, roles.inv(sup_r)) {
                    scratch_held.grow(vec_bytes(&m_ops), s)?;
                    scratch_held.push_vec(&mut all_chains, (m_ops, m_sup), s)?;
                }
                scratch_held.push_vec(&mut all_chains, (ops, sup_r), s)?;
            }
            _ => {}
        }
    }

    let mut role_info: Vec<(Role, bool, bool)> = Vec::new();
    scratch_held.reserve_vec(&mut role_info, unique_roles.len(), s)?;
    for &r in &unique_roles {
        if ix.is_universal(r) || roles.is_empty_role(r) {
            return Ok(None);
        }
        let counted = atmost_roles.iter().any(|&s| {
            roles.sub(s, r)
                || roles.sub(r, s)
                || roles
                    .inv(s)
                    .is_some_and(|si| roles.sub(si, r) || roles.sub(r, si))
        });
        if counted {
            return Ok(None);
        }
        let is_trans = trans_roles.contains(&r)
            || all_chains.iter().any(|(ops, sup)| {
                ops.len() == 2 && roles.sub(r, ops[0]) && roles.sub(r, ops[1]) && roles.sub(*sup, r)
            });
        for (ops, sup) in &all_chains {
            if roles.sub(*sup, r) && (!is_trans || !ops.iter().all(|&o| roles.sub(o, r))) {
                return Ok(None);
            }
        }
        let is_refl = roles.reflexive.iter().any(|&s| roles.sub(s, r));
        role_info.push((r, is_trans, is_refl));
    }

    let n_static = pos_sat.ctx.len();
    let (dyn_base, dyn_len) = pos_sat
        .dynamic
        .as_ref()
        .map_or((n_static as Ex, 0), |d| (d.base(), d.len()));
    let total_ctx = (dyn_base as usize).max(n_static) + dyn_len;
    let get_ctx = |c: usize| -> Option<&super::super::saturate::Ctx> {
        if c < n_static {
            pos_sat.ctx[c].get().map(|b| &**b)
        } else if c >= dyn_base as usize && (c - dyn_base as usize) < dyn_len {
            pos_sat.dynamic.as_ref().and_then(|d| d.get_ctx(c as Ex))
        } else {
            None
        }
    };

    let mut out_held = Held::new(s.meter);
    let mut def_unsat: Vec<bool> = Vec::new();
    let mut e_above_def: Vec<Vec<usize>> = Vec::new();
    out_held.reserve_vec(&mut def_unsat, m, s)?;
    out_held.reserve_vec(&mut e_above_def, m, s)?;
    def_unsat.resize(m, false);
    e_above_def.resize_with(m, Vec::new);

    let mut visited: Vec<u32> = Vec::new();
    scratch_held.reserve_vec(&mut visited, total_ctx, s)?;
    visited.resize(total_ctx, 0u32);
    let mut stamp: u32 = 0;
    let mut queue: Vec<usize> = Vec::new();

    for &(r, is_trans, is_refl) in &role_info {
        let mut role_held = Held::new(s.meter);
        let mut defs_by_x: FxHashMap<Ex, Vec<usize>> = FxHashMap::default();
        for i in 0..m {
            if def_role[i] == r && !pos_is_bot[i] {
                let entry = match defs_by_x.entry(def_filler[i]) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        role_held.grow(
                            (size_of::<Ex>() + size_of::<Vec<usize>>()).saturating_mul(2),
                            s,
                        )?;
                        e.insert(Vec::new())
                    }
                };
                role_held.push_vec(entry, i, s)?;
            }
        }
        if defs_by_x.is_empty() {
            continue;
        }
        let mut r_fwd: Vec<Vec<u32>> = Vec::new();
        let mut direct_hits: Vec<Vec<usize>> = Vec::new();
        role_held.reserve_vec(&mut r_fwd, total_ctx, s)?;
        role_held.reserve_vec(&mut direct_hits, total_ctx, s)?;
        r_fwd.resize_with(total_ctx, Vec::new);
        direct_hits.resize_with(total_ctx, Vec::new);
        for c in 0..total_ctx {
            if c.is_multiple_of(512) {
                poll(limits)?;
            }
            let Some(ctx) = get_ctx(c) else { continue };
            let st = ctx.st.lock();
            for (s_role, srcs) in &st.back {
                if roles.sub(*s_role, r) {
                    if !s.spend(1 + srcs.list.len())? {
                        return Ok(None);
                    }
                    for &src in &srcs.list {
                        if (src as usize) < total_ctx {
                            role_held.push_vec(&mut r_fwd[src as usize], c as u32, s)?;
                        }
                    }
                }
            }
            for &s_role in &st.loops {
                if roles.sub(s_role, r) {
                    role_held.push_vec(&mut r_fwd[c], c as u32, s)?;
                }
            }
            if !s.spend(1 + st.subs.len())? {
                return Ok(None);
            }
            for &sub in st.subs.iter() {
                if let Some(ds) = defs_by_x.get(&sub) {
                    role_held.reserve_vec(&mut direct_hits[c], ds.len(), s)?;
                    direct_hits[c].extend_from_slice(ds);
                }
            }
            if direct_hits[c].len() > 1 {
                direct_hits[c].sort_unstable();
                direct_hits[c].dedup();
            }
        }
        for v in &mut r_fwd {
            if v.len() > 1 {
                v.sort_unstable();
                v.dedup();
            }
        }

        // Check `owl:Thing ⊑ ∃r.X_i` (`D_i ⊑ ⊥`).
        {
            stamp = stamp.wrapping_add(1);
            if stamp == 0 {
                visited.fill(0);
                stamp = 1;
            }
            queue.clear();
            let top_c = TOP as usize;
            if top_c < total_ctx {
                if is_refl {
                    visited[top_c] = stamp;
                    scratch_held.push_vec(&mut queue, top_c, s)?;
                }
                for &nxt in &r_fwd[top_c] {
                    let u = nxt as usize;
                    if visited[u] != stamp {
                        visited[u] = stamp;
                        scratch_held.push_vec(&mut queue, u, s)?;
                    }
                }
            }
            let mut head = 0usize;
            while head < queue.len() {
                let u = queue[head];
                head += 1;
                if !s.spend(1 + direct_hits[u].len())? {
                    return Ok(None);
                }
                for &i in &direct_hits[u] {
                    def_unsat[i] = true;
                }
                if is_trans {
                    for &nxt in &r_fwd[u] {
                        let v = nxt as usize;
                        if visited[v] != stamp {
                            visited[v] = stamp;
                            scratch_held.push_vec(&mut queue, v, s)?;
                        }
                    }
                }
            }
        }

        // Check `P_j^+ ⊑ ∃r.X_i` (`D_i ⊑ D_j`).
        for j in 0..m {
            if j.is_multiple_of(256) {
                poll(limits)?;
            }
            if pos_is_bot[j] {
                continue;
            }
            let start_c = pos_ex[j] as usize;
            if start_c >= total_ctx {
                return Ok(None);
            }
            stamp = stamp.wrapping_add(1);
            if stamp == 0 {
                visited.fill(0);
                stamp = 1;
            }
            queue.clear();
            if is_refl {
                visited[start_c] = stamp;
                scratch_held.push_vec(&mut queue, start_c, s)?;
            }
            for &nxt in &r_fwd[start_c] {
                let u = nxt as usize;
                if visited[u] != stamp {
                    visited[u] = stamp;
                    scratch_held.push_vec(&mut queue, u, s)?;
                }
            }
            let mut head = 0usize;
            while head < queue.len() {
                let u = queue[head];
                head += 1;
                if !s.spend(1 + direct_hits[u].len())? {
                    return Ok(None);
                }
                if !direct_hits[u].is_empty() {
                    out_held.reserve_vec(&mut e_above_def[j], direct_hits[u].len(), s)?;
                    e_above_def[j].extend_from_slice(&direct_hits[u]);
                }
                if is_trans {
                    for &nxt in &r_fwd[u] {
                        let v = nxt as usize;
                        if visited[v] != stamp {
                            visited[v] = stamp;
                            scratch_held.push_vec(&mut queue, v, s)?;
                        }
                    }
                }
            }
        }
    }

    for j in 0..m {
        if def_unsat[j] || pos_is_bot[j] {
            e_above_def[j].clear();
            continue;
        }
        e_above_def[j].retain(|&i| !def_unsat[i] && !pos_is_bot[i]);
        e_above_def[j].sort_unstable();
        e_above_def[j].dedup();
    }

    Ok(Some((def_unsat, e_above_def, out_held)))
}

/// Extracts per-node functional-role disjointness signatures from a saturated Horn state:
/// for each functional role `f` in `det.core` and each class `D` appearing in
/// `det.disjoint_sets`, records `(f_idx, d_idx)` on every class node whose context has an
/// `f`-successor deriving `D`. Grouping classes by `(core_sig, func_sig)` separates
/// functional-role clashes in round 0 of [`make_consistent_buckets`].
fn extract_func_disj_sigs<'m>(
    sat: &Saturation,
    tax: &Taxonomy,
    det: &Detected<'_, '_>,
    s: &Scratch<'m>,
) -> Result<(Vec<Vec<u32>>, Held<'m>), Error> {
    let n_nodes = tax.nodes().len();
    let mut out_held = Held::new(s.meter);
    let mut sigs: Vec<Vec<u32>> = Vec::new();
    out_held.reserve_vec(&mut sigs, n_nodes, s)?;
    sigs.resize_with(n_nodes, Vec::new);
    if det.disjoint_sets.is_empty() {
        return Ok((sigs, out_held));
    }
    let Some(ix) = sat.index.as_ref() else {
        return Ok((sigs, out_held));
    };
    let roles = &ix.roles;
    let role_of = |prop: &ObjectPropertyExpression| -> Option<Role> {
        match prop {
            ObjectPropertyExpression::Property(p) => {
                sat.interner.role_id(&RoleName::Object(p.clone()))
            }
            ObjectPropertyExpression::InverseOf(p) => sat
                .interner
                .role_id(&RoleName::Inverse(p.clone()))
                .or_else(|| {
                    let r = sat.interner.role_id(&RoleName::Object(p.clone()))?;
                    roles.inv(r)
                }),
        }
    };
    let mut scratch_held = Held::new(s.meter);
    let mut func_roles: Vec<Role> = Vec::new();
    for &ax in &det.core {
        if !s.spend(1)? {
            return Ok((sigs, out_held));
        }
        if let K::FunctionalObjectProperty(p) = ax
            && let Some(r) = role_of(p)
        {
            scratch_held.push_vec(&mut func_roles, r, s)?;
        }
    }
    func_roles.sort_unstable();
    func_roles.dedup();
    if func_roles.is_empty() {
        return Ok((sigs, out_held));
    }
    let mut disj_ex: Vec<Ex> = Vec::new();
    for set in &det.disjoint_sets {
        if !s.spend(1 + set.len())? {
            return Ok((sigs, out_held));
        }
        for c in set {
            if let Some(ex) = sat.interner.class_ex(c) {
                scratch_held.push_vec(&mut disj_ex, ex, s)?;
            }
        }
    }
    disj_ex.sort_unstable();
    disj_ex.dedup();
    if disj_ex.is_empty() {
        return Ok((sigs, out_held));
    }
    let n_static = sat.ctx.len();
    let (dyn_base, dyn_len) = sat
        .dynamic
        .as_ref()
        .map_or((n_static as Ex, 0), |d| (d.base(), d.len()));
    let total_ctx = (dyn_base as usize).max(n_static) + dyn_len;
    let get_ctx = |c: usize| -> Option<&super::super::saturate::Ctx> {
        if c < n_static {
            sat.ctx[c].get().map(|b| &**b)
        } else if c >= dyn_base as usize && (c - dyn_base as usize) < dyn_len {
            sat.dynamic.as_ref().and_then(|d| d.get_ctx(c as Ex))
        } else {
            None
        }
    };
    let mut ctx_to_node: Vec<u32> = Vec::new();
    scratch_held.reserve_vec(&mut ctx_to_node, n_static, s)?;
    ctx_to_node.resize(n_static, u32::MAX);
    for (nid, node) in tax.nodes().iter().enumerate() {
        if !s.spend(1 + node.classes.len())? {
            return Ok((sigs, out_held));
        }
        for c in &node.classes {
            if let Some(ex) = sat.interner.class_ex(c)
                && (ex as usize) < n_static
            {
                ctx_to_node[ex as usize] = nid as u32;
            }
        }
    }
    let d_stride = disj_ex.len() as u32;
    let mut hits: Vec<u32> = Vec::new();
    for c in 0..total_ctx {
        if !s.spend(1)? {
            return Ok((sigs, out_held));
        }
        let Some(ctx) = get_ctx(c) else { continue };
        let st = ctx.st.lock();
        if st.back.is_empty() {
            continue;
        }
        if !s.spend(disj_ex.len())? {
            return Ok((sigs, out_held));
        }
        hits.clear();
        for (di, &de) in disj_ex.iter().enumerate() {
            if st.subs.contains(&de) {
                scratch_held.push_vec(&mut hits, di as u32, s)?;
            }
        }
        if hits.is_empty() {
            continue;
        }
        for (s_role, srcs) in &st.back {
            for (fi, &fr) in func_roles.iter().enumerate() {
                if !s.spend(1)? {
                    return Ok((sigs, out_held));
                }
                if !roles.sub(*s_role, fr) {
                    continue;
                }
                if !s.spend(srcs.list.len().saturating_mul(hits.len()))? {
                    return Ok((sigs, out_held));
                }
                let base = (fi as u32) * d_stride;
                for &src in &srcs.list {
                    let su = src as usize;
                    if su < n_static {
                        let nid = ctx_to_node[su];
                        if nid != u32::MAX {
                            let entry = &mut sigs[nid as usize];
                            for &di in &hits {
                                out_held.push_vec(entry, base + di, s)?;
                            }
                        }
                    }
                }
            }
        }
    }
    for v in &mut sigs {
        if !s.spend(1 + v.len())? {
            return Ok((sigs, out_held));
        }
        v.sort_unstable();
        v.dedup();
    }
    Ok((sigs, out_held))
}

#[cfg(test)]
mod core_tests {
    use super::super::tests::{class, classify, ontology};
    use super::*;

    #[test]
    fn seeded_queries_isolate_equal_roots_and_release_their_grants() {
        let axioms = ontology(
            "SubClassOf(:A ObjectAllValuesFrom(:r :B))
            DisjointClasses(:B :C)
            SubClassOf(:Anchor ObjectSomeValuesFrom(:r owl:Thing))
            SubClassOf(:Back ObjectSomeValuesFrom(ObjectInverseOf(:r) owl:Thing))",
        );
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let limits = Limits {
            threads: 2,
            ..Limits::default()
        };
        let (_, sat) = classify(&rows, &limits);
        assert!(core_sat_eligible(&sat));
        let prop = rows
            .iter()
            .find_map(|row| match row {
                K::SubClassOf(_, C::ObjectAllValuesFrom(p, _)) => Some(p),
                _ => None,
            })
            .unwrap();
        let r = core_role_of(&sat, prop).unwrap();
        let meter = Meter::new(None);
        let core = CoreIndex {
            classes: vec![core_class_ex(&sat, &class("A"))],
            proxies: vec![
                (r, core_class_ex(&sat, &class("B")).unwrap()),
                (r, core_class_ex(&sat, &class("C")).unwrap()),
            ],
            live: Live {
                sat,
                held: Held::new(&meter),
            },
            _held: Held::new(&meter),
        };
        let admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let session = Session {
            limits: &limits,
            admitted: &admitted,
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        for inverse in [None, Some(prop.inverse())] {
            let tests: [Clash<'_>; 2] = [(&[0], &[0]), (&[0], &[1])];
            let (flags, held) = core
                .run_core_queries(
                    tests
                        .into_iter()
                        .cycle()
                        .take(40)
                        .collect::<Vec<_>>()
                        .into_iter(),
                    inverse.as_ref(),
                    &session,
                    0,
                    &s,
                    &mut 0,
                )
                .unwrap()
                .unwrap();
            assert_eq!(flags, [false, true].repeat(20));
            assert_eq!(meter.mark(), vec_bytes(&flags));
            drop((flags, held));
            assert_eq!(meter.mark(), 0);
        }
    }
}
