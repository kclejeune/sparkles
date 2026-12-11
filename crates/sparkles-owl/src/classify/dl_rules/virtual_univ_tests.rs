//! Dedicated soundness, completeness, lifecycle, and stress tests for cautious
//! virtual universal-over-Skolem premises in [`super`].

use super::super::dl_norm::DlAx;
use super::super::index::{Axioms, Interner, Role, RoleName};
use super::super::{Classifier, Expansion, Limits};
use super::*;
use crate::model::{
    Axiom, AxiomKind, Class, ClassExpression, ObjectProperty, ObjectPropertyExpression,
    SubObjectPropertyExpression,
};
use std::collections::BTreeSet;

/// Minimal sink that records emitted messages, local conclusions, memory reservations,
/// and work charges, with optional work and memory bounds for mid-replay interruption tests.
struct VirtSink<'a> {
    run: &'a DlRun,
    sent: Vec<(Ex, Concl)>,
    local: Vec<Concl>,
    work: usize,
    work_limit: Option<usize>,
    mem_used: usize,
    mem_budget: Option<usize>,
    mem_reserved: usize,
    mem_released: usize,
    dl_admitted: usize,
    dl_committed: usize,
    stopped: bool,
    core_map: FxHashMap<Ex, Vec<Ex>>,
}

impl<'a> VirtSink<'a> {
    fn new(run: &'a DlRun) -> Self {
        Self {
            run,
            sent: Vec::new(),
            local: Vec::new(),
            work: 0,
            work_limit: None,
            mem_used: 0,
            mem_budget: None,
            mem_reserved: 0,
            mem_released: 0,
            dl_admitted: 0,
            dl_committed: 0,
            stopped: false,
            core_map: FxHashMap::default(),
        }
    }

    fn with_work_limit(mut self, limit: usize) -> Self {
        self.work_limit = Some(limit);
        self
    }

    fn with_mem_budget(mut self, budget: usize) -> Self {
        self.mem_budget = Some(budget);
        self
    }

    fn sent_hyps(&self) -> Vec<(Ex, Ex)> {
        self.sent
            .iter()
            .filter_map(|&(v, c)| match c {
                Concl::Hyp(a) => Some((v, a)),
                _ => None,
            })
            .collect()
    }
}

impl Sink for VirtSink<'_> {
    fn send(&mut self, to: Ex, c: Concl) {
        self.sent.push((to, c));
    }

    fn me(&mut self, c: Concl) {
        self.local.push(c);
    }

    fn busy(&self) -> bool {
        !self.local.is_empty()
    }

    fn core(&self, _ix: &Index, e: Ex, out: &mut Vec<Ex>) {
        out.clear();
        if let Some(c) = self.core_map.get(&e) {
            out.extend_from_slice(c);
        }
    }

    fn dl(&self) -> &DlRun {
        self.run
    }

    fn reserve_data(&mut self, bytes: usize) -> bool {
        if !self.go_on() {
            self.stopped = true;
            return false;
        }
        if let Some(budget) = self.mem_budget
            && self.mem_used.saturating_add(bytes) > budget
        {
            self.stopped = true;
            return false;
        }
        self.mem_used += bytes;
        self.mem_reserved += bytes;
        true
    }

    fn release_data(&mut self, bytes: usize) {
        self.mem_used = self.mem_used.saturating_sub(bytes);
        self.mem_released += bytes;
    }

    fn admit_dl(&mut self, bytes: usize) -> bool {
        if !self.go_on() {
            self.stopped = true;
            return false;
        }
        if let Some(budget) = self.mem_budget
            && self.mem_used.saturating_add(bytes) > budget
        {
            self.stopped = true;
            return false;
        }
        self.mem_used += bytes;
        self.dl_admitted += bytes;
        true
    }

    fn commit_dl(&mut self, reserved: usize, actual: usize) {
        self.mem_used = self.mem_used.saturating_sub(reserved) + actual;
        self.dl_committed += actual;
    }

    fn worked(&mut self, n: usize) {
        self.work = self.work.saturating_add(n);
        let _ = self.run.count(n);
        if self.work_limit.is_some_and(|l| self.work > l) {
            self.stopped = true;
        }
    }

    fn stopped(&self) -> bool {
        self.stopped || self.work_limit.is_some_and(|l| self.work > l)
    }

    fn go_on(&self) -> bool {
        !self.stopped()
    }
}

/// Applies pending local `Sub` units and drains `flush` until quiescence (or interruption).
fn saturate_ctx(ix: &Index, me: Ex, st: &mut State, out: &mut VirtSink<'_>, step_budget: usize) {
    for _ in 0..100_000 {
        if st.bottom || out.stopped() {
            break;
        }
        if !out.local.is_empty() {
            let local = std::mem::take(&mut out.local);
            for c in local {
                if let Concl::Sub(d) = c {
                    if d == BOTTOM {
                        st.bottom = true;
                        break;
                    }
                    if st.subs.insert(d) {
                        sub(ix, me, st, d, out);
                    }
                }
            }
            continue;
        }
        let progressed = flush(ix, me, st, out, step_budget);
        if progressed == 0 && out.local.is_empty() {
            break;
        }
    }
}

type NonFState = (bool, BTreeSet<Ex>, BTreeSet<(Vec<Lit>, Vec<Lit>)>);

/// Canonical snapshot of all live non-`F` clauses and derived units (plus `bottom`), used
/// to check exact semantic parity between virtual and eager modes.
fn non_f_semantic_state(st: &State) -> NonFState {
    let subs: BTreeSet<Ex> = st.subs.iter().copied().collect();
    let mut clauses = BTreeSet::new();
    if let Some(d) = dl(st) {
        for (i, s) in d.store.clauses.iter().enumerate() {
            if d.store.is_dead(i) {
                continue;
            }
            if s.c.head().len() == 1 && s.c.head()[0].kind() == F {
                continue;
            }
            clauses.insert((s.c.body().to_vec(), s.c.head().to_vec()));
        }
    }
    (st.bottom, subs, clauses)
}

/// Counts live or dead stored clauses in `st` whose single head literal is `F(_, filler)`.
fn count_stored_f_clauses(st: &State, filler: Ex) -> usize {
    dl(st).map_or(0, |d| {
        d.store
            .clauses
            .iter()
            .filter(|s| {
                s.c.head().len() == 1 && s.c.head()[0].kind() == F && s.c.head()[0].atom() == filler
            })
            .count()
    })
}

fn cls(name: &str) -> Class {
    Class::new(format!("urn:test:{name}"))
}

fn ce(name: &str) -> ClassExpression {
    ClassExpression::Class(cls(name))
}

fn prop(name: &str) -> ObjectPropertyExpression {
    ObjectPropertyExpression::Property(ObjectProperty::new(format!("urn:test:{name}")))
}

fn sub_ax(sub: ClassExpression, sup: ClassExpression) -> Axiom {
    Axiom::sub_class_of(sub, sup)
}

fn union(cs: impl IntoIterator<Item = ClassExpression>) -> ClassExpression {
    ClassExpression::ObjectUnionOf(cs.into_iter().collect())
}

fn inter(cs: impl IntoIterator<Item = ClassExpression>) -> ClassExpression {
    ClassExpression::ObjectIntersectionOf(cs.into_iter().collect())
}

fn classify_cautious(
    axioms: &[Axiom],
    virt: bool,
    dl_work: Option<usize>,
) -> super::super::Classification {
    with_virt_univ(virt, || {
        let mut k = Classifier::of(axioms);
        k.classify(&Limits {
            threads: 1,
            counting: false,
            rooted: false,
            dl_work,
            expansion: Expansion::Cautious,
            ..Limits::default()
        })
        .expect("cautious classification succeeds")
    })
}

fn taxonomy_signature(c: &super::super::Classification) -> (bool, Vec<String>, Vec<String>) {
    let mut unsat: Vec<String> = c
        .taxonomy
        .unsatisfiable()
        .map(|x| x.iri().to_string())
        .collect();
    unsat.sort();
    let mut axs: Vec<String> = c
        .taxonomy
        .axioms()
        .into_iter()
        .map(|a| format!("{a:?}"))
        .collect();
    axs.sort();
    (c.consistent, unsat, axs)
}

/// Fixture builder for direct `dl_rules` tests with `n` Skolem existentials `e_k = ∃role_k.F_k`
/// guarded by `G_k`, role `r`, optional subrole `s ⊑ r`, universal `u = ∀r.B`, and optional
/// second universal holder `h_guard`.
struct DirectFixture {
    ix: Index,
    expr_count: usize,
    me: Ex,
    r: Role,
    s: Role,
    b: Ex,
    u: Ex,
    h_guard: Ex,
    h_guard2: Ex,
    guards: Vec<Ex>,
    guards2: Vec<Ex>,
    exists: Vec<Ex>,
    #[allow(dead_code)]
    fillers: Vec<Ex>,
}

impl DirectFixture {
    fn build(n: usize, use_subrole: bool, shared_target: bool) -> Self {
        let mut it = Interner::new();
        let r_prop = ObjectProperty::new("urn:test:r");
        let r = it.role(RoleName::Object(r_prop.clone()));
        let r_inv = it.role(RoleName::Inverse(r_prop));
        let (s, s_inv) = if use_subrole {
            let s_prop = ObjectProperty::new("urn:test:s");
            (
                it.role(RoleName::Object(s_prop.clone())),
                it.role(RoleName::Inverse(s_prop)),
            )
        } else {
            (r, r_inv)
        };
        let me = it.class(&cls("P"));
        let b = it.class(&cls("B"));
        let u = it.node(Node::Forall(r, b));
        let h_guard = it.class(&cls("HG1"));
        let h_guard2 = it.class(&cls("HG2"));
        let shared_hyp = it.fresh_class();

        let mut guards = Vec::with_capacity(n);
        let mut guards2 = Vec::with_capacity(n);
        let mut fillers = Vec::with_capacity(n);
        let mut exists = Vec::with_capacity(n);
        let mut hyp_map: FxHashMap<Ex, Ex> = FxHashMap::default();
        let mut ax = Axioms::default();
        if use_subrole {
            ax.role_subs.push((s, r));
            ax.role_subs.push((s_inv, r_inv));
        }
        // Register transitive self-composition on r to mirror transitive universals.
        ax.chains.push((vec![r, r], r));
        ax.subs.push((me, TOP));
        ax.subs.push((h_guard, u));
        ax.subs.push((h_guard2, h_guard));
        for k in 0..n {
            let g = it.class(&cls(&format!("G{k}")));
            let g2 = it.class(&cls(&format!("G2_{k}")));
            let f = it.class(&cls(&format!("F{k}")));
            let e = it.node(Node::Exist(s, f));
            let h = if shared_target {
                shared_hyp
            } else {
                it.fresh_class()
            };
            hyp_map.insert(e, h);
            ax.subs.push((g, e));
            ax.subs.push((g2, g));
            guards.push(g);
            guards2.push(g2);
            fillers.push(f);
            exists.push(e);
        }
        ax.dl = Some(Box::new(DlAx {
            hyp: hyp_map,
            counting: false,
            order: false,
            ..DlAx::default()
        }));
        let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();
        let expr_count = it.len();
        Self {
            ix,
            expr_count,
            me,
            r,
            s,
            b,
            u,
            h_guard,
            h_guard2,
            guards,
            guards2,
            exists,
            fillers,
        }
    }

    fn hyp_target(&self, k: usize) -> Ex {
        dix(&self.ix).hyp[&self.exists[k]]
    }

    fn unit_target(&self, k: usize) -> Ex {
        self.ix.head(self.exists[k]).succ
    }
}

/// Runs a 2,000-successor stress test across:
/// (b) ZERO denials -> 0 stored `F(_, B)` clauses, 0 materialized_f, 0 demanded_joins.
/// (a) ONE denial   -> exact conflicting guard recovered, 0 stored `F(_, B)` clauses.
/// (c) ALL denials  -> all N guards recovered cleanly under bounded step budget.
#[test]
fn stress_2000_conditional_successors_zero_one_and_all_denials() {
    const N: usize = 2000;
    let fx = DirectFixture::build(N, false, false);
    let run = DlRun::new(false, Default::default());
    let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));

    // (b) ZERO denials
    let mut st = State {
        init: true,
        ..State::default()
    };
    let mut out = VirtSink::new(&run);
    // Conditional universal holder: HG1(x) -> ∀r.B(x)
    derive(
        &fx.ix,
        &mut st,
        (vec![Lit::x(fx.h_guard)], vec![Lit::x(fx.u)]),
        &mut out,
    );
    // 2,000 conditional r-successors: G_k(x) -> r(x, f_k(x))
    for k in 0..N {
        derive(
            &fx.ix,
            &mut st,
            (
                vec![Lit::x(fx.guards[k])],
                vec![Lit::rl(fx.exists[k], fx.r)],
            ),
            &mut out,
        );
    }
    saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 64);

    let stats_zero = run.virt_univ_stats();
    assert_eq!(
        count_stored_f_clauses(&st, fx.b),
        0,
        "zero-denial stress test must store zero B(f_k(x)) clauses"
    );
    assert_eq!(stats_zero.materialized_f, 0);
    assert_eq!(stats_zero.demanded_joins, 0);
    assert_eq!(stats_zero.deferred_edges, N);
    assert_eq!(stats_zero.deferred_holders, 1);
    assert_eq!(stats_zero.hyp_markers, N);
    assert!(dl(&st).unwrap().is_idle());
    assert!(!st.interrupted);

    // (a) Exactly ONE successor returns a denial requiring B
    let hit = 1337;
    let hit_target = fx.hyp_target(hit);
    assert!(pred_c(
        &fx.ix, fx.me, &mut st, hit_target, deny_cid, &mut out
    ));
    saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 64);

    let stats_one = run.virt_univ_stats();
    assert_eq!(
        count_stored_f_clauses(&st, fx.b),
        0,
        "single-denial demand must still store zero B(f_k(x)) clauses"
    );
    assert_eq!(stats_one.materialized_f, 0);
    assert_eq!(stats_one.demanded_joins, 1);

    let mut expected_guard = vec![Lit::x(fx.h_guard), Lit::x(fx.guards[hit])];
    expected_guard.sort_unstable();
    let empty_heads: BTreeSet<Vec<Lit>> = dl(&st)
        .unwrap()
        .store
        .clauses
        .iter()
        .enumerate()
        .filter(|&(i, s)| !dl(&st).unwrap().store.is_dead(i) && s.c.head().is_empty())
        .map(|(_, s)| s.c.body().to_vec())
        .collect();
    assert_eq!(
        empty_heads,
        BTreeSet::from([expected_guard]),
        "parent must recover ONLY the exact guards of the single conflicting edge"
    );

    // (c) ALL 2,000 successors return denials (bounded step budget for fairness/resumability)
    for k in 0..N {
        if k == hit {
            continue;
        }
        let target = fx.hyp_target(k);
        assert!(pred_c(&fx.ix, fx.me, &mut st, target, deny_cid, &mut out));
    }
    saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 16);

    let all_empty_heads: BTreeSet<Vec<Lit>> = dl(&st)
        .unwrap()
        .store
        .clauses
        .iter()
        .enumerate()
        .filter(|&(i, s)| !dl(&st).unwrap().store.is_dead(i) && s.c.head().is_empty())
        .map(|(_, s)| s.c.body().to_vec())
        .collect();
    assert_eq!(all_empty_heads.len(), N);
    for k in 0..N {
        let mut g = vec![Lit::x(fx.h_guard), Lit::x(fx.guards[k])];
        g.sort_unstable();
        assert!(
            all_empty_heads.contains(&g),
            "missing recovered guard for edge {k}"
        );
    }
    assert_eq!(count_stored_f_clauses(&st, fx.b), 0);
    assert!(dl(&st).unwrap().is_idle());
}

/// Compares virtual vs eager mode for exact parity on cases (a), (b), and (c) with 64
/// conditional successors, verifying identical derived non-`F` clauses and units.
#[test]
fn parity_virtual_vs_eager_zero_one_and_all_denials() {
    const N: usize = 64;
    let fx = DirectFixture::build(N, false, false);

    for case in ["zero", "one", "all"] {
        let run_case = |virt: bool| {
            with_virt_univ(virt, || {
                let run = DlRun::new(false, Default::default());
                let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));
                let mut st = State {
                    init: true,
                    ..State::default()
                };
                let mut out = VirtSink::new(&run);
                derive(
                    &fx.ix,
                    &mut st,
                    (vec![Lit::x(fx.h_guard)], vec![Lit::x(fx.u)]),
                    &mut out,
                );
                for k in 0..N {
                    derive(
                        &fx.ix,
                        &mut st,
                        (
                            vec![Lit::x(fx.guards[k])],
                            vec![Lit::rl(fx.exists[k], fx.r)],
                        ),
                        &mut out,
                    );
                }
                saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
                match case {
                    "zero" => {}
                    "one" => {
                        pred_c(
                            &fx.ix,
                            fx.me,
                            &mut st,
                            fx.hyp_target(17),
                            deny_cid,
                            &mut out,
                        );
                        saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
                    }
                    "all" => {
                        for k in 0..N {
                            pred_c(&fx.ix, fx.me, &mut st, fx.hyp_target(k), deny_cid, &mut out);
                        }
                        saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 16);
                    }
                    _ => unreachable!(),
                }
                let hyps: BTreeSet<(Ex, Ex)> = out.sent_hyps().into_iter().collect();
                (
                    non_f_semantic_state(&st),
                    hyps,
                    count_stored_f_clauses(&st, fx.b),
                )
            })
        };

        let (virt_state, virt_hyps, virt_f) = run_case(true);
        let (eager_state, eager_hyps, eager_f) = run_case(false);
        assert_eq!(virt_state, eager_state, "semantic mismatch for case={case}");
        assert_eq!(virt_hyps, eager_hyps, "hyp marker mismatch for case={case}");
        assert_eq!(virt_f, 0, "virtual mode stored F clauses for case={case}");
        assert_eq!(
            eager_f, N,
            "eager mode baseline stored F clauses for case={case}"
        );
    }
}

/// Permutes ALL SIX arrival orders (covering holder-last, edge-last, and PredC-last) across
/// all combinations of (unit vs conditional holder) × (implicit EL unit edge vs conditional
/// RL edge) × (direct role vs subrole `s ⊑ r`), asserting exact parity with eager mode.
#[test]
fn parity_all_six_arrival_orders_and_subrole_and_unit_edge() {
    #[derive(Clone, Copy, Debug)]
    enum Event {
        Holder,
        Edge,
        Pred,
    }
    let orders = [
        [Event::Holder, Event::Edge, Event::Pred],
        [Event::Edge, Event::Holder, Event::Pred],
        [Event::Edge, Event::Pred, Event::Holder],
        [Event::Pred, Event::Edge, Event::Holder],
        [Event::Holder, Event::Pred, Event::Edge],
        [Event::Pred, Event::Holder, Event::Edge],
    ];

    for use_subrole in [false, true] {
        let fx = DirectFixture::build(2, use_subrole, false);
        for unit_holder in [false, true] {
            for unit_edge in [false, true] {
                for order in orders {
                    let run_order = |virt: bool| {
                        with_virt_univ(virt, || {
                            let run = DlRun::new(false, Default::default());
                            let deny_cid =
                                run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));
                            let mut st = State {
                                init: true,
                                ..State::default()
                            };
                            let mut out = VirtSink::new(&run);
                            let tgt = if unit_edge {
                                fx.unit_target(0)
                            } else {
                                fx.hyp_target(0)
                            };
                            for ev in order {
                                match ev {
                                    Event::Holder => {
                                        if unit_holder {
                                            if st.subs.insert(fx.u) {
                                                sub(&fx.ix, fx.me, &mut st, fx.u, &mut out);
                                            }
                                        } else {
                                            derive(
                                                &fx.ix,
                                                &mut st,
                                                (vec![Lit::x(fx.h_guard)], vec![Lit::x(fx.u)]),
                                                &mut out,
                                            );
                                        }
                                    }
                                    Event::Edge => {
                                        if unit_edge {
                                            let e = fx.exists[0];
                                            if st.subs.insert(e) {
                                                sub(&fx.ix, fx.me, &mut st, e, &mut out);
                                            }
                                        } else {
                                            derive(
                                                &fx.ix,
                                                &mut st,
                                                (
                                                    vec![Lit::x(fx.guards[0])],
                                                    vec![Lit::rl(fx.exists[0], fx.s)],
                                                ),
                                                &mut out,
                                            );
                                        }
                                    }
                                    Event::Pred => {
                                        pred_c(&fx.ix, fx.me, &mut st, tgt, deny_cid, &mut out);
                                    }
                                }
                                saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 8);
                            }
                            if unit_edge {
                                assert!(
                                    dl(&st).is_none_or(|d| d.edges().is_empty()),
                                    "implicit EL unit edge must not be inserted into DlSt::edges"
                                );
                            }
                            let hyps: BTreeSet<(Ex, Ex)> = out.sent_hyps().into_iter().collect();
                            (
                                non_f_semantic_state(&st),
                                hyps,
                                count_stored_f_clauses(&st, fx.b),
                            )
                        })
                    };

                    let (v_state, v_hyps, v_f) = run_order(true);
                    let (e_state, e_hyps, _e_f) = run_order(false);
                    assert_eq!(
                        v_state, e_state,
                        "mismatch for subrole={use_subrole} unit_holder={unit_holder} unit_edge={unit_edge} order={order:?}"
                    );
                    assert_eq!(
                        v_hyps, e_hyps,
                        "hyp mismatch for subrole={use_subrole} unit_holder={unit_holder} unit_edge={unit_edge} order={order:?}"
                    );
                    assert_eq!(v_f, 0);
                    // Verify the expected clash/guard actually fired!
                    if unit_holder && unit_edge {
                        assert!(
                            v_state.0,
                            "unit+unit must derive bottom for order={order:?}"
                        );
                    } else {
                        let mut want = Vec::new();
                        if !unit_holder {
                            want.push(Lit::x(fx.h_guard));
                        }
                        if !unit_edge {
                            want.push(Lit::x(fx.guards[0]));
                        }
                        want.sort_unstable();
                        assert!(
                            v_state.2.contains(&(want, Vec::new())),
                            "missing expected denial guard for subrole={use_subrole} unit_holder={unit_holder} unit_edge={unit_edge} order={order:?}"
                        );
                    }
                }
            }
        }
    }
}

/// Verifies that multiple Skolem functions sharing the SAME target preserve their distinct
/// function symbols `f_k` and distinct guards `G_k` during on-demand `Pred` replay.
#[test]
fn shared_target_preserves_distinct_skolem_functions_and_guards() {
    let fx = DirectFixture::build(8, false, true);
    let run_mode = |virt: bool| {
        with_virt_univ(virt, || {
            let run = DlRun::new(false, Default::default());
            let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));
            let mut st = State {
                init: true,
                ..State::default()
            };
            let mut out = VirtSink::new(&run);
            let shared_hyp = fx.hyp_target(0);
            for k in 0..8 {
                assert_eq!(fx.hyp_target(k), shared_hyp);
                if k > 0 {
                    assert_ne!(fx.exists[k], fx.exists[0], "distinct Skolem functions");
                }
            }
            // Deliver PredC first, then 4 conditional edges to the shared target, then holder last!
            pred_c(&fx.ix, fx.me, &mut st, shared_hyp, deny_cid, &mut out);
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 16);
            for k in 0..4 {
                derive(
                    &fx.ix,
                    &mut st,
                    (
                        vec![Lit::x(fx.guards[k])],
                        vec![Lit::rl(fx.exists[k], fx.r)],
                    ),
                    &mut out,
                );
            }
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 16);
            // Holder arrives last!
            derive(
                &fx.ix,
                &mut st,
                (vec![Lit::x(fx.h_guard)], vec![Lit::x(fx.u)]),
                &mut out,
            );
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 16);
            (non_f_semantic_state(&st), count_stored_f_clauses(&st, fx.b))
        })
    };

    let (v_state, v_f) = run_mode(true);
    let (e_state, _) = run_mode(false);
    assert_eq!(v_state, e_state);
    assert_eq!(v_f, 0);
    for k in 0..4 {
        let mut want = vec![Lit::x(fx.h_guard), Lit::x(fx.guards[k])];
        want.sort_unstable();
        assert!(v_state.2.contains(&(want, Vec::new())));
    }
}

/// Verifies that when subsumption retires a weaker holder or role premise, a stronger
/// premise arriving afterward still wakes prior demands and derives the stronger guard.
#[test]
fn subsumption_retired_premise_woken_by_stronger_premise() {
    let fx = DirectFixture::build(2, false, false);

    // Case A: holder subsumption (HG1 ∧ HG2 -> u retired by HG1 -> u, then unit u)
    for virt in [true, false] {
        with_virt_univ(virt, || {
            let run = DlRun::new(false, Default::default());
            let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));
            let mut st = State {
                init: true,
                ..State::default()
            };
            let mut out = VirtSink::new(&run);
            // Edge + weak holder arrive first.
            derive(
                &fx.ix,
                &mut st,
                (
                    vec![Lit::x(fx.guards[0])],
                    vec![Lit::rl(fx.exists[0], fx.r)],
                ),
                &mut out,
            );
            derive(
                &fx.ix,
                &mut st,
                (
                    vec![Lit::x(fx.h_guard), Lit::x(fx.h_guard2)],
                    vec![Lit::x(fx.u)],
                ),
                &mut out,
            );
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
            let weak_hid = dl(&st)
                .unwrap()
                .store
                .clauses
                .iter()
                .position(|s| s.c.head() == [Lit::x(fx.u)])
                .expect("weak holder stored");
            // PredC arrives while weak holder is live.
            pred_c(&fx.ix, fx.me, &mut st, fx.hyp_target(0), deny_cid, &mut out);
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);

            // Stronger holder HG1 -> u arrives, retiring weak_hid via subsumption!
            derive(
                &fx.ix,
                &mut st,
                (vec![Lit::x(fx.h_guard)], vec![Lit::x(fx.u)]),
                &mut out,
            );
            assert!(
                dl(&st).unwrap().store.is_dead(weak_hid),
                "subsumption must retire weak holder (virt={virt})"
            );
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);

            let mut stronger = vec![Lit::x(fx.h_guard), Lit::x(fx.guards[0])];
            stronger.sort_unstable();
            assert!(
                non_f_semantic_state(&st)
                    .2
                    .contains(&(stronger, Vec::new())),
                "stronger holder must wake prior demand (virt={virt})"
            );

            // Even stronger: unit holder `u` arrives, retiring HG1 -> u!
            if st.subs.insert(fx.u) {
                sub(&fx.ix, fx.me, &mut st, fx.u, &mut out);
            }
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
            assert!(
                non_f_semantic_state(&st)
                    .2
                    .contains(&(vec![Lit::x(fx.guards[0])], Vec::new())),
                "unit holder must wake prior demand and derive G0 -> bottom (virt={virt})"
            );
            if virt {
                assert_eq!(count_stored_f_clauses(&st, fx.b), 0);
            }
        });
    }

    // Case B: role subsumption (G0 ∧ G2_0 -> rl retired by G0 -> rl, then unit e0)
    for virt in [true, false] {
        with_virt_univ(virt, || {
            let run = DlRun::new(false, Default::default());
            let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));
            let mut st = State {
                init: true,
                ..State::default()
            };
            let mut out = VirtSink::new(&run);
            if st.subs.insert(fx.u) {
                sub(&fx.ix, fx.me, &mut st, fx.u, &mut out);
            }
            derive(
                &fx.ix,
                &mut st,
                (
                    vec![Lit::x(fx.guards[0]), Lit::x(fx.guards2[0])],
                    vec![Lit::rl(fx.exists[0], fx.r)],
                ),
                &mut out,
            );
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
            let weak_rid = dl(&st)
                .unwrap()
                .store
                .clauses
                .iter()
                .position(|s| s.c.head() == [Lit::rl(fx.exists[0], fx.r)])
                .expect("weak role clause stored");
            pred_c(&fx.ix, fx.me, &mut st, fx.hyp_target(0), deny_cid, &mut out);
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);

            // Stronger role clause G0 -> rl retires weak_rid!
            derive(
                &fx.ix,
                &mut st,
                (
                    vec![Lit::x(fx.guards[0])],
                    vec![Lit::rl(fx.exists[0], fx.r)],
                ),
                &mut out,
            );
            assert!(
                dl(&st).unwrap().store.is_dead(weak_rid),
                "subsumption must retire weak role clause (virt={virt})"
            );
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
            assert!(
                non_f_semantic_state(&st)
                    .2
                    .contains(&(vec![Lit::x(fx.guards[0])], Vec::new())),
                "stronger role premise must wake prior demand (virt={virt})"
            );

            // Unit existential e0 arrives, deriving bottom!
            let e0 = fx.exists[0];
            if st.subs.insert(e0) {
                sub(&fx.ix, fx.me, &mut st, e0, &mut out);
            }
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
            assert!(
                st.bottom,
                "unit existential must wake prior demand and derive bottom (virt={virt})"
            );
            if virt {
                assert_eq!(count_stored_f_clauses(&st, fx.b), 0);
            }
        });
    }
}

/// Verifies that a work-budget stop or memory-budget stop mid-replay leaves the context
/// marked interrupted and non-idle (never silently certifying completeness).
#[test]
fn budget_stop_mid_replay_marks_incomplete_and_non_idle() {
    const N: usize = 64;
    let fx = DirectFixture::build(N, false, true);
    let run = DlRun::new(false, Default::default());
    let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));

    // Set up 64 conditional r-edges with distinct guards G_k all sharing ONE hypothetical
    // target, plus PredC demand BEFORE the conditional holder arrives. Because each edge
    // derives a distinct guard `HG1 ∧ G_k -> ⊥`, deriving edge 0 does not subsume `HG1 -> u`
    // and replay must step across all 64 edges unless interrupted by work/memory limits.
    let mut st = State {
        init: true,
        ..State::default()
    };
    let mut setup_out = VirtSink::new(&run);
    for k in 0..N {
        derive(
            &fx.ix,
            &mut st,
            (
                vec![Lit::x(fx.guards[k])],
                vec![Lit::rl(fx.exists[k], fx.r)],
            ),
            &mut setup_out,
        );
    }
    saturate_ctx(&fx.ix, fx.me, &mut st, &mut setup_out, 128);
    let shared_hyp = fx.hyp_target(0);
    for k in 0..N {
        assert_eq!(fx.hyp_target(k), shared_hyp);
    }
    pred_c(&fx.ix, fx.me, &mut st, shared_hyp, deny_cid, &mut setup_out);
    saturate_ctx(&fx.ix, fx.me, &mut st, &mut setup_out, 128);

    // Enqueue conditional holder -> wakes a VirtReplay::Holder over all 64 reaching edges.
    derive(
        &fx.ix,
        &mut st,
        (vec![Lit::x(fx.h_guard)], vec![Lit::x(fx.u)]),
        &mut setup_out,
    );
    // Process ONLY the holder clause (1 clause) so VirtReplay::Holder is queued.
    let processed = flush(&fx.ix, fx.me, &mut st, &mut setup_out, 1);
    assert_eq!(processed, 1);
    assert!(
        !dl(&st).unwrap().is_idle(),
        "queued virtual replay must report !is_idle()"
    );

    // Case 1: tight work limit stops mid-replay.
    let mut st_work = st.clone();
    let mut limited = VirtSink::new(&run).with_work_limit(2);
    let _ = flush(&fx.ix, fx.me, &mut st_work, &mut limited, 100);
    assert!(limited.stopped(), "work limit must trigger stop");
    assert!(
        st_work.interrupted,
        "stopped replay must set st.interrupted"
    );
    assert!(
        dl(&st_work).unwrap().store.interrupted,
        "stopped replay must set store.interrupted"
    );
    assert!(
        !dl(&st_work).unwrap().is_idle(),
        "interrupted replay must not report is_idle()"
    );

    // Case 2: tight memory budget stops mid-replay.
    let mut st_mem = st.clone();
    let mut oom = VirtSink::new(&run).with_mem_budget(16);
    let _ = flush(&fx.ix, fx.me, &mut st_mem, &mut oom, 100);
    assert!(oom.stopped(), "memory budget must trigger stop");
    assert!(st_mem.interrupted, "OOM replay must set st.interrupted");
    assert!(
        dl(&st_mem).unwrap().store.interrupted,
        "OOM replay must set store.interrupted"
    );
    assert!(
        !dl(&st_mem).unwrap().is_idle(),
        "OOM replay must not report is_idle()"
    );
}

/// Verifies `bytes_poll`, `is_idle`, `names_changed`, `shift_scratch`, and `shift_contexts`
/// on a `DlSt` with populated `VirtUniv` state.
#[test]
fn virt_univ_lifecycle_bytes_invalidation_and_context_shift() {
    let fx = DirectFixture::build(4, false, false);
    let run = DlRun::new(false, Default::default());
    let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));
    let mut st = State {
        init: true,
        ..State::default()
    };
    let mut out = VirtSink::new(&run);

    // Populate edges, demands, and a queued replay.
    for k in 0..2 {
        derive(
            &fx.ix,
            &mut st,
            (
                vec![Lit::x(fx.guards[k])],
                vec![Lit::rl(fx.exists[k], fx.r)],
            ),
            &mut out,
        );
    }
    saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
    let t0 = fx.hyp_target(0);
    pred_c(&fx.ix, fx.me, &mut st, t0, deny_cid, &mut out);
    derive(
        &fx.ix,
        &mut st,
        (vec![Lit::x(fx.h_guard)], vec![Lit::x(fx.u)]),
        &mut out,
    );
    let _ = flush(&fx.ix, fx.me, &mut st, &mut out, 1);

    let d = dl(&st).unwrap();
    assert!(!d.is_idle(), "pending replay makes DlSt non-idle");
    let total_bytes = d.bytes();
    assert!(
        total_bytes > std::mem::size_of::<DlSt>() + std::mem::size_of::<VirtUniv>(),
        "bytes_poll must include VirtUniv heap allocations"
    );

    // names_changed: untouched expression vector (covering all index expressions) returns false;
    // marking filler `b` returns true!
    let mut changed = vec![false; fx.expr_count];
    assert!(
        !d.names_changed(&changed),
        "names_changed must not falsely trigger on dynamic target ids"
    );
    changed[fx.b as usize] = true;
    assert!(
        d.names_changed(&changed),
        "names_changed must detect changed universal filler / demand atom"
    );

    // shift_scratch & shift_contexts: shift targets >= t0 by +100.
    let from = t0;
    let delta = 100;
    let mut noop = |_| Ok(());
    let scratch = d.shift_scratch(from, &mut noop).unwrap();
    assert!(
        scratch > 0,
        "shift_scratch must account for VirtUniv tables"
    );

    let mut shifted = d.clone();
    shifted.shift_contexts(from, delta, &mut noop).unwrap();
    let vu = shifted.virt.as_deref().unwrap();
    assert!(vu.target_roles_seen.contains(&(fx.r, t0 + delta)));
    assert!(!vu.target_roles_seen.contains(&(fx.r, t0)));
    assert!(vu.demands.contains_key(&(t0 + delta, fx.b)));
    assert!(vu.demanded_atoms_by_target.contains_key(&(t0 + delta)));
    assert!(vu.demanded_targets[&fx.b].contains(&(t0 + delta)));
    assert!(vu.targets_by_role[&fx.r].contains(&(t0 + delta)));
    match vu.replay_queue[vu.replay_head] {
        VirtReplay::Holder { target, .. } => assert_eq!(target, t0 + delta),
        other => panic!("expected queued Holder replay, got {other:?}"),
    }
}

/// End-to-end cautious Tier D test: two predecessors `P1` and `P2` sharing the SAME
/// successor target `C` (and a conditional pair `Q1`, `Q2` sharing one hypothetical target).
/// Verifies `Hyp(B)` does NOT leak `B` from `P1` to `P2`.
#[test]
fn end_to_end_shared_target_no_hyp_leak_across_predecessors() {
    use ClassExpression as C;
    let r = prop("r");
    let axioms = vec![
        // Force Tier D disjunctive classification.
        sub_ax(ce("P1"), union([ce("X"), ce("Y")])),
        sub_ax(ce("P2"), union([ce("X"), ce("Y")])),
        // P1 has both ∃r.C and ∀r.B; P2 has ONLY ∃r.C!
        sub_ax(
            ce("P1"),
            C::ObjectSomeValuesFrom(r.clone(), Box::new(ce("C"))),
        ),
        sub_ax(
            ce("P1"),
            C::ObjectAllValuesFrom(r.clone(), Box::new(ce("B"))),
        ),
        sub_ax(
            ce("P2"),
            C::ObjectSomeValuesFrom(r.clone(), Box::new(ce("C"))),
        ),
        // C ⊓ B ⊑ ⊥ -> P1 is unsatisfiable, P2 must remain satisfiable!
        Axiom::disjoint_classes([ce("C"), ce("B")]),
        // Conditional variant: Q1 and Q2 both conditionally branch to ∃r.C2,
        // only Q1 carries ∀r.B2, and C2 ⊓ B2 ⊑ ⊥ -> Q1 ⊑ Alt, Q2 must NOT entail Alt.
        sub_ax(
            ce("Q1"),
            union([
                ce("Alt"),
                C::ObjectSomeValuesFrom(r.clone(), Box::new(ce("C2"))),
            ]),
        ),
        sub_ax(
            ce("Q1"),
            C::ObjectAllValuesFrom(r.clone(), Box::new(ce("B2"))),
        ),
        sub_ax(
            ce("Q2"),
            union([ce("Alt"), C::ObjectSomeValuesFrom(r, Box::new(ce("C2")))]),
        ),
        Axiom::disjoint_classes([ce("C2"), ce("B2")]),
    ];

    let virt = classify_cautious(&axioms, true, None);
    let eager = classify_cautious(&axioms, false, None);
    assert!(virt.complete && eager.complete);
    assert_eq!(taxonomy_signature(&virt), taxonomy_signature(&eager));

    assert!(virt.taxonomy.is_unsatisfiable(&cls("P1")));
    assert!(
        !virt.taxonomy.is_unsatisfiable(&cls("P2")),
        "Hyp(B) must not leak across predecessors sharing target C"
    );
    assert!(virt.taxonomy.is_subclass(&cls("Q1"), &cls("Alt")));
    assert!(
        !virt.taxonomy.is_subclass(&cls("Q2"), &cls("Alt")),
        "Hyp(B2) must not leak across conditional predecessors"
    );
}

/// End-to-end cautious Tier D parity test: transitive universal + subrole `s ⊑ r` +
/// mixed eligible and ineligible clauses (`∀r.⊥`, multi-head universal holder `Δ ≠ ∅`,
/// multi-head role clause `Λ ≠ ∅`, and multi-atom `Pred` demand `B1 ∧ B2 ⊑ ⊥`).
#[test]
fn end_to_end_parity_transitive_subrole_and_mixed_ineligible() {
    use ClassExpression as C;
    let r = prop("r");
    let s = prop("s");
    let axioms = vec![
        Axiom::new(AxiomKind::TransitiveObjectProperty(r.clone())),
        Axiom::new(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(s.clone()),
            r.clone(),
        )),
        // Transitive universal over subrole s ⊑ r + multi-atom denial B1 ⊓ B2 ⊑ ⊥
        sub_ax(
            ce("A"),
            C::ObjectAllValuesFrom(r.clone(), Box::new(ce("B1"))),
        ),
        sub_ax(
            ce("A"),
            C::ObjectAllValuesFrom(r.clone(), Box::new(ce("B2"))),
        ),
        sub_ax(
            ce("A"),
            union([
                ce("Escape"),
                C::ObjectSomeValuesFrom(s.clone(), Box::new(ce("Mid"))),
            ]),
        ),
        sub_ax(
            ce("Mid"),
            C::ObjectSomeValuesFrom(s.clone(), Box::new(ce("Leaf"))),
        ),
        sub_ax(inter([ce("Leaf"), ce("B1"), ce("B2")]), ce("NothingCls")),
        sub_ax(
            ce("NothingCls"),
            ClassExpression::Class(Class::new(crate::vocab::OWL_NOTHING)),
        ),
        // ∀r.⊥ (BOTTOM universal — must materialize eagerly, never stay virtual!)
        sub_ax(
            ce("BotParent"),
            C::ObjectAllValuesFrom(
                r.clone(),
                Box::new(ClassExpression::Class(Class::new(
                    crate::vocab::OWL_NOTHING,
                ))),
            ),
        ),
        sub_ax(
            ce("BotParent"),
            union([
                ce("BotEscape"),
                C::ObjectSomeValuesFrom(s.clone(), Box::new(ce("Any"))),
            ]),
        ),
        // Multi-head holder (Δ ≠ ∅): M1 ⊑ Keep ⊔ ∀r.Bad, M1 ⊑ ∃s.BadPeer, Bad ⊓ BadPeer ⊑ ⊥
        sub_ax(
            ce("M1"),
            union([ce("Keep"), C::ObjectAllValuesFrom(r, Box::new(ce("Bad")))]),
        ),
        sub_ax(
            ce("M1"),
            C::ObjectSomeValuesFrom(s, Box::new(ce("BadPeer"))),
        ),
        Axiom::disjoint_classes([ce("Bad"), ce("BadPeer")]),
    ];

    let virt = classify_cautious(&axioms, true, None);
    let eager = classify_cautious(&axioms, false, None);
    assert!(virt.complete && eager.complete);
    assert_eq!(taxonomy_signature(&virt), taxonomy_signature(&eager));
    assert!(virt.taxonomy.is_subclass(&cls("A"), &cls("Escape")));
    assert!(
        virt.taxonomy
            .is_subclass(&cls("BotParent"), &cls("BotEscape"))
    );
    assert!(virt.taxonomy.is_subclass(&cls("M1"), &cls("Keep")));
}

/// End-to-end cautious Tier D test with cancellation mid-saturation: an interrupted run must
/// report incomplete (`!complete`) and never silently certify completeness.
#[test]
fn end_to_end_cancellation_reports_incomplete() {
    use ClassExpression as C;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let r = prop("r");
    let mut axioms = vec![
        Axiom::new(AxiomKind::TransitiveObjectProperty(r.clone())),
        sub_ax(
            ce("Root"),
            C::ObjectAllValuesFrom(r.clone(), Box::new(ce("B"))),
        ),
    ];
    for k in 0..80 {
        let g = ce(&format!("G{k}"));
        let f = ce(&format!("F{k}"));
        axioms.push(sub_ax(
            ce("Root"),
            union([g, C::ObjectSomeValuesFrom(r.clone(), Box::new(f.clone()))]),
        ));
        axioms.push(Axiom::disjoint_classes([f, ce("B")]));
    }
    // Measure total cancellation polls on an uninterrupted run, then cancel mid-run so
    // cancellation lands cleanly inside saturation rather than before saturation starts.
    let measure = Arc::new(AtomicUsize::new(0));
    let measure_cb = measure.clone();
    let full = with_virt_univ(true, || {
        let mut k = Classifier::of(&axioms);
        k.classify(&Limits {
            threads: 1,
            counting: false,
            rooted: false,
            partial: true,
            cancelled: Some(Arc::new(move || {
                measure_cb.fetch_add(1, Ordering::Relaxed);
                false
            })),
            expansion: Expansion::Cautious,
            ..Limits::default()
        })
        .expect("uninterrupted classification succeeds")
    });
    assert!(full.complete);
    let total_polls = measure.load(Ordering::Relaxed);
    assert!(total_polls > 2, "expected multiple cancellation polls");

    let mut saw_partial = false;
    for frac in [1usize, 2, 3] {
        let cutoff = (total_polls * frac / 4).max(1);
        let polls = Arc::new(AtomicUsize::new(0));
        let cancel_polls = polls.clone();
        let res = with_virt_univ(true, || {
            let mut k = Classifier::of(&axioms);
            k.classify(&Limits {
                threads: 1,
                counting: false,
                rooted: false,
                partial: true,
                cancelled: Some(Arc::new(move || {
                    cancel_polls.fetch_add(1, Ordering::Relaxed) >= cutoff
                })),
                expansion: Expansion::Cautious,
                ..Limits::default()
            })
        });
        match res {
            Ok(c) => {
                assert!(
                    !c.complete,
                    "cancelled run at cutoff={cutoff}/{total_polls} must never certify completeness"
                );
                assert!(!c.complete_for_taken);
                saw_partial = true;
            }
            Err(super::super::Error::Cancelled) => {}
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert!(
        saw_partial || total_polls <= 4,
        "expected at least one mid-saturation partial answer (total_polls={total_polls})"
    );
}

/// Verifies diamond subrole hierarchy deduplication (`s ⊑ r1`, `s ⊑ r2`): when both `r1`
/// and `r2` hold a unit universal for `B` (or one holds a unit and the other holds a weaker
/// conditional holder for `B`), on-demand `Pred` enumeration emits exactly ONE proof pair.
#[test]
fn diamond_subrole_hierarchy_deduplicates_holder_proofs() {
    let mut it = Interner::new();
    let p_r1 = ObjectProperty::new("urn:test:r1");
    let p_r2 = ObjectProperty::new("urn:test:r2");
    let p_s = ObjectProperty::new("urn:test:s");
    let r1 = it.role(RoleName::Object(p_r1.clone()));
    let r1_inv = it.role(RoleName::Inverse(p_r1));
    let r2 = it.role(RoleName::Object(p_r2.clone()));
    let r2_inv = it.role(RoleName::Inverse(p_r2));
    let s = it.role(RoleName::Object(p_s.clone()));
    let s_inv = it.role(RoleName::Inverse(p_s));

    let me = it.class(&cls("P"));
    let b = it.class(&cls("B"));
    let u1 = it.node(Node::Forall(r1, b));
    let u2 = it.node(Node::Forall(r2, b));
    let hg = it.class(&cls("HG"));
    let g = it.class(&cls("G"));
    let f = it.class(&cls("F"));
    let e = it.node(Node::Exist(s, f));
    let h = it.fresh_class();

    let mut hyp_map = FxHashMap::default();
    hyp_map.insert(e, h);
    let mut ax = Axioms::default();
    ax.role_subs.push((s, r1));
    ax.role_subs.push((s, r2));
    ax.role_subs.push((s_inv, r1_inv));
    ax.role_subs.push((s_inv, r2_inv));
    ax.subs.push((me, TOP));
    ax.subs.push((g, e));
    ax.subs.push((hg, u2));
    ax.dl = Some(Box::new(DlAx {
        hyp: hyp_map,
        counting: false,
        order: false,
        ..DlAx::default()
    }));
    let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

    // Case 1: unit ∀r1.B + unit ∀r2.B + conditional HG -> ∀r2.B -> must emit only 1 virtual join!
    let run = DlRun::new(false, Default::default());
    let deny_cid = run.table.push(Clause::new(vec![Lit::x(b)], Vec::new()));
    let mut st = State {
        init: true,
        ..State::default()
    };
    let mut out = VirtSink::new(&run);
    if st.subs.insert(u1) {
        sub(&ix, me, &mut st, u1, &mut out);
    }
    if st.subs.insert(u2) {
        sub(&ix, me, &mut st, u2, &mut out);
    }
    derive(&ix, &mut st, (vec![Lit::x(hg)], vec![Lit::x(u2)]), &mut out);
    derive(
        &ix,
        &mut st,
        (vec![Lit::x(g)], vec![Lit::rl(e, s)]),
        &mut out,
    );
    saturate_ctx(&ix, me, &mut st, &mut out, 32);
    pred_c(&ix, me, &mut st, h, deny_cid, &mut out);
    saturate_ctx(&ix, me, &mut st, &mut out, 32);

    let stats = run.virt_univ_stats();
    assert_eq!(
        stats.demanded_joins, 1,
        "diamond superroles r1, r2 with unit holders must emit exactly 1 virtual join"
    );
    assert_eq!(stats.hyp_markers, 1, "Hyp(B) sent exactly once to h");
    assert!(
        non_f_semantic_state(&st)
            .2
            .contains(&(vec![Lit::x(g)], Vec::new()))
    );

    // Case 2: unit ∀r1.B + conditional HG -> ∀r2.B -> unit on r1 subsumes conditional on r2!
    let run2 = DlRun::new(false, Default::default());
    let deny_cid2 = run2.table.push(Clause::new(vec![Lit::x(b)], Vec::new()));
    let mut st2 = State {
        init: true,
        ..State::default()
    };
    let mut out2 = VirtSink::new(&run2);
    if st2.subs.insert(u1) {
        sub(&ix, me, &mut st2, u1, &mut out2);
    }
    derive(
        &ix,
        &mut st2,
        (vec![Lit::x(hg)], vec![Lit::x(u2)]),
        &mut out2,
    );
    derive(
        &ix,
        &mut st2,
        (vec![Lit::x(g)], vec![Lit::rl(e, s)]),
        &mut out2,
    );
    saturate_ctx(&ix, me, &mut st2, &mut out2, 32);
    pred_c(&ix, me, &mut st2, h, deny_cid2, &mut out2);
    saturate_ctx(&ix, me, &mut st2, &mut out2, 32);

    assert_eq!(
        run2.virt_univ_stats().demanded_joins,
        1,
        "unit holder on r1 must subsume conditional holder on r2 across diamond"
    );
    assert!(
        non_f_semantic_state(&st2)
            .2
            .contains(&(vec![Lit::x(g)], Vec::new()))
    );
}

/// End-to-end cautious Tier D stress parity test with transitive universal and conditional
/// successors: verifies exact taxonomy parity between virtual and eager modes and checks
/// that virtual mode avoids storing the universal cross-product when successors do not clash.
#[test]
fn end_to_end_stress_parity_and_clause_reduction() {
    use ClassExpression as C;
    const N: usize = 60;
    let r = prop("r");
    let mut axioms = vec![
        Axiom::new(AxiomKind::TransitiveObjectProperty(r.clone())),
        sub_ax(
            ce("Parent"),
            C::ObjectAllValuesFrom(r.clone(), Box::new(ce("B"))),
        ),
        sub_ax(
            ce("Parent"),
            C::ObjectAllValuesFrom(r.clone(), Box::new(ce("B2"))),
        ),
        sub_ax(
            ce("Parent"),
            C::ObjectAllValuesFrom(r.clone(), Box::new(ce("B3"))),
        ),
        // Force Tier D disjunctive on Parent
        sub_ax(ce("Parent"), union([ce("Mode1"), ce("Mode2")])),
    ];
    for k in 0..N {
        let f = ce(&format!("Succ{k}"));
        // Unit EL successors on Parent
        axioms.push(sub_ax(
            ce("Parent"),
            C::ObjectSomeValuesFrom(r.clone(), Box::new(f.clone())),
        ));
        // Only successor 23 clashes with B (via transitive universal)
        if k == 23 {
            axioms.push(sub_ax(
                f,
                C::ObjectSomeValuesFrom(r.clone(), Box::new(ce("BadLeaf"))),
            ));
            axioms.push(Axiom::disjoint_classes([ce("BadLeaf"), ce("B")]));
        }
    }
    let virt = classify_cautious(&axioms, true, None);
    let eager = classify_cautious(&axioms, false, None);
    assert!(virt.complete && eager.complete);
    assert_eq!(taxonomy_signature(&virt), taxonomy_signature(&eager));
    assert!(virt.taxonomy.is_unsatisfiable(&cls("Parent")));
    assert!(
        virt.stats.dl_stored < eager.stats.dl_stored,
        "virtual mode should store fewer clauses than eager ({} vs {})",
        virt.stats.dl_stored,
        eager.stats.dl_stored
    );
}

/// Regression test for P1-1:
/// 1. Wide-body `Pred` clause in virtual mode scans linearly and bills literal reads through
///    the work meter, stopping cleanly under a tight work cap instead of doing unmetered
///    quadratic work.
/// 2. Late-holder replay over many role-rejected demands charges each visited demand ID to
///    the work meter before calling `pred`, stopping mid-loop under a tight work cap.
#[test]
fn wide_body_pred_and_role_rejected_replay_respect_work_cap() {
    // Part 1: wide-body Pred clause `A_0 ∧ ... ∧ A_{W-1} ∧ B -> ⊥` with all `A_k` satisfied
    // via virtual universals `∀r.A_k` (so Pass 0, Pass 1, and Pass 2 all walk the wide body).
    const W: usize = 300;
    let mut it = Interner::new();
    let r_prop = ObjectProperty::new("urn:test:r");
    let r = it.role(RoleName::Object(r_prop.clone()));
    let r_inv = it.role(RoleName::Inverse(r_prop));
    let other_prop = ObjectProperty::new("urn:test:other_r");
    let other_r = it.role(RoleName::Object(other_prop.clone()));
    let other_r_inv = it.role(RoleName::Inverse(other_prop));

    let me = it.class(&cls("P"));
    let b = it.class(&cls("B"));
    let u_b = it.node(Node::Forall(r, b));
    let hg = it.class(&cls("HG"));
    let g0 = it.class(&cls("G0"));
    let f0 = it.class(&cls("F0"));
    let e0 = it.node(Node::Exist(r, f0));
    let h0 = it.fresh_class();

    let mut atoms = Vec::with_capacity(W);
    let mut u_atoms = Vec::with_capacity(W);
    let mut ax = Axioms::default();
    ax.subs.push((me, TOP));
    ax.subs.push((hg, u_b));
    ax.subs.push((g0, e0));
    for k in 0..W {
        let a = it.class(&cls(&format!("WideA{k}")));
        let ua = it.node(Node::Forall(r, a));
        ax.subs.push((me, ua));
        atoms.push(a);
        u_atoms.push(ua);
    }
    // Keep `other_r` registered in the index as an unrelated role.
    let dummy_f = it.class(&cls("DummyF"));
    let dummy_e = it.node(Node::Exist(other_r, dummy_f));
    ax.subs.push((me, dummy_e));
    let _ = (r_inv, other_r_inv);

    let mut hyp_map = FxHashMap::default();
    hyp_map.insert(e0, h0);
    ax.dl = Some(Box::new(DlAx {
        hyp: hyp_map,
        counting: false,
        order: false,
        ..DlAx::default()
    }));
    let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

    // Build wide body `[X(A_0), ..., X(A_{W-1}), X(B)] -> ⊥`.
    let mut wide_body: Vec<Lit> = atoms.iter().map(|&a| Lit::x(a)).collect();
    wide_body.push(Lit::x(b));

    let run = DlRun::new(false, Default::default());
    let wide_cid = run.table.push(Clause::new(wide_body, Vec::new()));
    let mut base_st = State {
        init: true,
        ..State::default()
    };
    let mut setup_out = VirtSink::new(&run);
    for &ua in &u_atoms {
        if base_st.subs.insert(ua) {
            sub(&ix, me, &mut base_st, ua, &mut setup_out);
        }
    }
    if base_st.subs.insert(u_b) {
        sub(&ix, me, &mut base_st, u_b, &mut setup_out);
    }
    derive(
        &ix,
        &mut base_st,
        (vec![Lit::x(g0)], vec![Lit::rl(e0, r)]),
        &mut setup_out,
    );
    saturate_ctx(&ix, me, &mut base_st, &mut setup_out, 64);

    // Unbounded run succeeds and derives `G0 -> ⊥` with zero stored `F(_, B)` clauses.
    let mut st_full = base_st.clone();
    let mut full_out = VirtSink::new(&run);
    assert!(pred_c(&ix, me, &mut st_full, h0, wide_cid, &mut full_out));
    saturate_ctx(&ix, me, &mut st_full, &mut full_out, 64);
    assert!(!st_full.interrupted);
    assert!(
        full_out.work >= W / WORK_READS,
        "wide-body Pred must bill linear literal reads to work meter (got work={})",
        full_out.work
    );
    assert!(
        non_f_semantic_state(&st_full)
            .2
            .contains(&(vec![Lit::x(g0)], Vec::new())),
        "unbounded wide-body Pred must derive G0 -> bottom"
    );
    assert_eq!(count_stored_f_clauses(&st_full, b), 0);

    // Tight work limit stops wide-body Pred cleanly and marks interrupted.
    let mut st_cap = base_st.clone();
    let mut cap_out = VirtSink::new(&run).with_work_limit(4);
    let _ = pred_c(&ix, me, &mut st_cap, h0, wide_cid, &mut cap_out);
    assert!(cap_out.stopped(), "tight work cap must stop wide-body Pred");
    assert!(
        st_cap.interrupted,
        "stopped wide-body Pred must mark st.interrupted"
    );
    assert!(
        dl(&st_cap).unwrap().store.interrupted,
        "stopped wide-body Pred must mark store.interrupted"
    );

    // Part 2: late-holder replay over many role-rejected demands (`B(x) ∧ other_r(y, x) -> Y_k`).
    // Every demand fails the `meets` role test for `e0` (whose role is `r`, not `other_r`),
    // yet replay must still bill every visited demand ID and stop mid-loop under a work cap.
    const M: usize = 2500;
    let run_rej = DlRun::new(false, Default::default());
    let mut st_rej = State {
        init: true,
        ..State::default()
    };
    let mut setup_rej = VirtSink::new(&run_rej);
    derive(
        &ix,
        &mut st_rej,
        (vec![Lit::x(g0)], vec![Lit::rl(e0, r)]),
        &mut setup_rej,
    );
    saturate_ctx(&ix, me, &mut st_rej, &mut setup_rej, 32);

    // Register M distinct demands on `(h0, b)` that all require unrelated role `other_r`.
    for k in 0..M {
        let head_lit = Lit::y(atoms[k % W]);
        let extra_body = Lit::x(atoms[(k / W) % W]);
        let cid = run_rej.table.push(Clause::new(
            vec![Lit::x(b), extra_body, Lit::ry(other_r)],
            vec![head_lit],
        ));
        let _ = pred_c(&ix, me, &mut st_rej, h0, cid, &mut setup_rej);
    }
    saturate_ctx(&ix, me, &mut st_rej, &mut setup_rej, 32);
    assert_eq!(
        dl(&st_rej).unwrap().virt.as_deref().unwrap().demands[&(h0, b)].len(),
        M
    );

    // Late conditional holder `HG -> ∀r.B` arrives -> queues `VirtReplay::Holder` over M demands.
    derive(
        &ix,
        &mut st_rej,
        (vec![Lit::x(hg)], vec![Lit::x(u_b)]),
        &mut setup_rej,
    );
    assert_eq!(flush(&ix, me, &mut st_rej, &mut setup_rej, 1), 1);
    assert!(!dl(&st_rej).unwrap().is_idle());

    let joins_before = run_rej.virt_univ_stats().demanded_joins;
    let mut limited = VirtSink::new(&run_rej).with_work_limit(8);
    let _ = flush(&ix, me, &mut st_rej, &mut limited, 64);
    let joins_visited = run_rej.virt_univ_stats().demanded_joins - joins_before;

    assert!(
        limited.stopped(),
        "tight work cap must stop role-rejected late-holder replay"
    );
    assert!(
        limited.work > 8,
        "role-rejected demands must bill work before calling pred (work={})",
        limited.work
    );
    assert!(
        joins_visited < M,
        "replay must stop mid-loop instead of scanning all {M} role-rejected demands (visited={joins_visited})"
    );
    assert!(st_rej.interrupted);
    assert!(dl(&st_rej).unwrap().store.interrupted);
    assert!(!dl(&st_rej).unwrap().is_idle());
}

/// Regression test for P1-2: when an ineligible universal holder (`∀r.⊥` in `sub`, or a
/// multi-head universal clause `HG -> ∀r.B ∨ Alt` in `process`) arrives after a wide fanout
/// of edges in virtual mode, fallback materialization streams borrowed premises directly
/// through `Found::push_admitted` and refuses under a tight memory budget before any
/// unmetered snapshot allocation.
#[test]
fn wide_fanout_ineligible_holder_fallback_refuses_under_tight_budget() {
    const N: usize = 1000;
    let mut it = Interner::new();
    let r_prop = ObjectProperty::new("urn:test:r");
    let r = it.role(RoleName::Object(r_prop.clone()));
    let _r_inv = it.role(RoleName::Inverse(r_prop));

    let me = it.class(&cls("P"));
    let b = it.class(&cls("B"));
    let alt = it.class(&cls("Alt"));
    let hg = it.class(&cls("HG"));
    let u_bot = it.node(Node::Forall(r, BOTTOM));
    let u_b = it.node(Node::Forall(r, b));

    let mut guards = Vec::with_capacity(N);
    let mut exists = Vec::with_capacity(N);
    let mut hyp_map = FxHashMap::default();
    let mut ax = Axioms::default();
    ax.subs.push((me, TOP));
    ax.subs.push((hg, u_bot));
    ax.subs.push((hg, u_b));
    ax.subs.push((me, alt));
    for k in 0..N {
        let g = it.class(&cls(&format!("G{k}")));
        let f = it.class(&cls(&format!("F{k}")));
        let e = it.node(Node::Exist(r, f));
        let h = it.fresh_class();
        hyp_map.insert(e, h);
        ax.subs.push((g, e));
        guards.push(g);
        exists.push(e);
    }
    ax.dl = Some(Box::new(DlAx {
        hyp: hyp_map,
        counting: false,
        order: false,
        ..DlAx::default()
    }));
    let ix = Index::build(&ax, &mut it, None, &|| false).unwrap();

    // Populate N conditional edges (with virtual mode active so zero `F` clauses exist yet).
    let setup_run = DlRun::new(false, Default::default());
    let mut base_st = State {
        init: true,
        ..State::default()
    };
    let mut setup_out = VirtSink::new(&setup_run);
    for k in 0..N {
        derive(
            &ix,
            &mut base_st,
            (vec![Lit::x(guards[k])], vec![Lit::rl(exists[k], r)]),
            &mut setup_out,
        );
    }
    saturate_ctx(&ix, me, &mut base_st, &mut setup_out, 2000);
    assert!(!base_st.interrupted);

    // Case A: `∀r.⊥` unit arrival (`sub`) under a budget large enough to record the
    // ineligible holder, but far smaller than a 1000-element premise snapshot.
    let run_bot = DlRun::new(false, Default::default());
    let mut st_bot = base_st.clone();
    let budget_bot = 256;
    let mut tight_bot = VirtSink::new(&run_bot).with_mem_budget(budget_bot);
    assert!(st_bot.subs.insert(u_bot));
    sub(&ix, me, &mut st_bot, u_bot, &mut tight_bot);

    assert!(tight_bot.stopped(), "tight budget must stop ∀r.⊥ fallback");
    assert!(st_bot.interrupted);
    assert!(dl(&st_bot).unwrap().store.interrupted);
    assert_eq!(
        dl(&st_bot)
            .unwrap()
            .virt
            .as_deref()
            .unwrap()
            .ineligible_holders
            .len(),
        1,
        "∀r.⊥ holder must have been recorded before streaming fallback hit budget"
    );
    let mat_bot = run_bot.virt_univ_stats().materialized_f;
    assert!(
        mat_bot < 16,
        "streaming ∀r.⊥ fallback must stop after at most a few admitted conclusions, not all {N} (got {mat_bot})"
    );
    assert!(
        tight_bot.mem_used <= budget_bot,
        "memory usage {} must never exceed budget {}",
        tight_bot.mem_used,
        budget_bot
    );

    // Case B: multi-head ineligible holder `HG -> ∀r.B ∨ Alt` (`process`) under tight budget.
    let run_multi = DlRun::new(false, Default::default());
    let mut st_multi = base_st.clone();
    let mut prep_multi = VirtSink::new(&run_multi);
    derive(
        &ix,
        &mut st_multi,
        (vec![Lit::x(hg)], vec![Lit::x(u_b), Lit::x(alt)]),
        &mut prep_multi,
    );
    let budget_multi = 1024;
    let mut tight_multi = VirtSink::new(&run_multi).with_mem_budget(budget_multi);
    let _ = flush(&ix, me, &mut st_multi, &mut tight_multi, 1);

    assert!(
        tight_multi.stopped(),
        "tight budget must stop multi-head ineligible holder fallback"
    );
    assert!(st_multi.interrupted);
    assert!(dl(&st_multi).unwrap().store.interrupted);
    assert_eq!(
        dl(&st_multi)
            .unwrap()
            .virt
            .as_deref()
            .unwrap()
            .ineligible_holders
            .len(),
        1,
        "multi-head holder must have been recorded before streaming fallback hit budget"
    );
    let mat_multi = run_multi.virt_univ_stats().materialized_f;
    assert!(
        mat_multi > 0 && mat_multi < 32,
        "streaming multi-head fallback must stop after at most a few admitted conclusions, not all {N} (got {mat_multi})"
    );
    assert!(
        tight_multi.mem_used <= budget_multi,
        "memory usage {} must never exceed budget {}",
        tight_multi.mem_used,
        budget_multi
    );

    // Unbounded control: verify both fallback paths complete and materialize all N conclusions.
    let run_ok = DlRun::new(false, Default::default());
    let mut st_ok = base_st.clone();
    let mut ok_out = VirtSink::new(&run_ok);
    assert!(st_ok.subs.insert(u_bot));
    sub(&ix, me, &mut st_ok, u_bot, &mut ok_out);
    assert!(!st_ok.interrupted);
    assert_eq!(run_ok.virt_univ_stats().materialized_f, N);
}

/// Regression fixture for P2-3: places a virtual `Pred` demand on the ordinary EL successor
/// `v1 = h.succ` BEFORE unit promotion of `e0` (covering both promotion from a prior
/// conditional edge to a distinct hypothetical target `v2 != v1` and direct promotion with
/// no prior conditional edge), and asserts both delivery of `Hyp(B)` to `v1` and replay of
/// the prior `Pred` demand on promotion, with exact semantic parity against eager mode.
#[test]
fn unit_promotion_delivers_hyp_and_replays_prior_demand_on_ordinary_el_successor() {
    let fx = DirectFixture::build(2, false, false);
    let e0 = fx.exists[0];
    let v1 = fx.unit_target(0);
    let v2 = fx.hyp_target(0);
    assert_ne!(
        v1, v2,
        "ordinary EL successor v1 and hypothetical target v2 must be distinct"
    );

    // Case 1: conditional holder `HG1 -> ∀r.B` + conditional edge `G0 -> rl(e0, r)` (to v2)
    // + prior Pred demand on ordinary EL successor `v1` BEFORE unit promotion of `e0`.
    let run_case1 = |virt: bool| -> (NonFState, usize, usize) {
        with_virt_univ(virt, || {
            let run = DlRun::new(false, Default::default());
            let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));
            let mut st = State {
                init: true,
                ..State::default()
            };
            let mut out = VirtSink::new(&run);

            // Conditional holder and conditional edge to v2 arrive first.
            derive(
                &fx.ix,
                &mut st,
                (vec![Lit::x(fx.h_guard)], vec![Lit::x(fx.u)]),
                &mut out,
            );
            derive(
                &fx.ix,
                &mut st,
                (vec![Lit::x(fx.guards[0])], vec![Lit::rl(e0, fx.r)]),
                &mut out,
            );
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);

            assert!(
                out.sent_hyps().contains(&(v2, fx.b)),
                "conditional edge must deliver Hyp(B) to hypothetical target v2 (virt={virt})"
            );
            assert!(
                !out.sent_hyps().contains(&(v1, fx.b)),
                "Hyp(B) must not be delivered to ordinary EL successor v1 before promotion (virt={virt})"
            );

            // Place Pred demand directly on ordinary EL successor `v1` BEFORE promotion!
            assert!(pred_c(&fx.ix, fx.me, &mut st, v1, deny_cid, &mut out));
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
            assert!(
                !non_f_semantic_state(&st)
                    .2
                    .contains(&(vec![Lit::x(fx.h_guard)], Vec::new())),
                "prior demand on v1 must not fire before e0 is promoted to a unit (virt={virt})"
            );
            assert!(
                !out.sent_hyps().contains(&(v1, fx.b)),
                "recording demand on v1 must not prematurely deliver Hyp(B) (virt={virt})"
            );

            // Promote `e0` to a unit existential restriction.
            assert!(st.subs.insert(e0));
            sub(&fx.ix, fx.me, &mut st, e0, &mut out);
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);

            if virt {
                assert!(
                    out.sent_hyps().contains(&(v1, fx.b)),
                    "virtual unit promotion must deliver Hyp(B) to ordinary EL successor v1"
                );
            }
            assert!(
                non_f_semantic_state(&st)
                    .2
                    .contains(&(vec![Lit::x(fx.h_guard)], Vec::new())),
                "unit promotion must replay prior Pred demand on ordinary EL successor v1 (virt={virt})"
            );
            (
                non_f_semantic_state(&st),
                count_stored_f_clauses(&st, fx.b),
                run.virt_univ_stats().demanded_joins,
            )
        })
    };

    let (v_state, v_f, v_joins) = run_case1(true);
    let (e_state, _, _) = run_case1(false);
    assert_eq!(v_state, e_state);
    assert_eq!(v_f, 0);
    assert!(
        v_joins >= 1,
        "virtual unit promotion must replay prior demand on ordinary EL successor v1"
    );

    // Case 2: unit holder `∀r.B` + prior Pred demand on ordinary EL successor `v1` with NO
    // prior conditional edge, followed by unit promotion of `e0` -> delivers Hyp(B) to `v1`
    // and replays prior demand to derive `bottom`.
    let run_case2 = |virt: bool| -> (NonFState, usize, usize) {
        with_virt_univ(virt, || {
            let run = DlRun::new(false, Default::default());
            let deny_cid = run.table.push(Clause::new(vec![Lit::x(fx.b)], Vec::new()));
            let mut st = State {
                init: true,
                ..State::default()
            };
            let mut out = VirtSink::new(&run);

            assert!(st.subs.insert(fx.u));
            sub(&fx.ix, fx.me, &mut st, fx.u, &mut out);
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);

            assert!(pred_c(&fx.ix, fx.me, &mut st, v1, deny_cid, &mut out));
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);
            assert!(!st.bottom);
            assert!(!out.sent_hyps().contains(&(v1, fx.b)));

            assert!(st.subs.insert(e0));
            sub(&fx.ix, fx.me, &mut st, e0, &mut out);
            saturate_ctx(&fx.ix, fx.me, &mut st, &mut out, 32);

            assert!(
                out.sent_hyps().contains(&(v1, fx.b)),
                "direct unit promotion must deliver Hyp(B) to ordinary EL successor v1 (virt={virt})"
            );
            assert!(
                st.bottom,
                "direct unit promotion must replay prior Pred demand on v1 to derive bottom (virt={virt})"
            );
            (
                non_f_semantic_state(&st),
                count_stored_f_clauses(&st, fx.b),
                run.virt_univ_stats().demanded_joins,
            )
        })
    };

    let (v_state2, v_f2, v_joins2) = run_case2(true);
    let (e_state2, _, _) = run_case2(false);
    assert_eq!(v_state2, e_state2);
    assert_eq!(v_f2, 0);
    assert!(v_joins2 >= 1);
}

fn classify_counting(
    axioms: &[Axiom],
    virt: bool,
    threads: usize,
    dl_work: Option<usize>,
) -> super::super::Classification {
    with_virt_univ(virt, || {
        let mut k = Classifier::of(axioms);
        k.classify(&Limits {
            threads,
            counting: true,
            rooted: false,
            dl_work,
            expansion: Expansion::Cautious,
            ..Limits::default()
        })
        .expect("counting cautious classification succeeds")
    })
}

fn parse_ofn(body: &str) -> Vec<Axiom> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<urn:test:countvirt:>)\nOntology(\n{body}\n)"
    ))
    .expect("valid OFN test ontology")
    .axioms
}

/// Normalizes an unrooted counting ontology into `(Index, Interner)` so tests can inspect
/// `DlIx::counting`, `DlIx::virt_univ_role_safe`, and `DlIx::virt_univ_fun_safe` directly.
fn build_counting_index(axioms: &[Axiom]) -> (Index, Interner) {
    let mut it = Interner::new();
    let mut ax = Axioms::default();
    let mut outside = Vec::new();
    for a in axioms {
        if super::super::index::normalize(&a.kind, &mut it, &mut ax).is_some() {
            outside.push(&a.kind);
        }
    }
    let allowed = super::super::dl_norm::Allowed {
        counting: true,
        rooted: false,
        ..Default::default()
    };
    let dl = super::super::dl_norm::normalize(&outside, &mut it, &mut ax, None, &|| false, allowed)
        .expect("dl_norm succeeds")
        .map(|(_, d)| d)
        .unwrap_or_default();
    for set in &mut ax.disjoint {
        set.sort_unstable();
    }
    ax.dl = Some(Box::new(dl));
    let ix = Index::build(&ax, &mut it, None, &|| false).expect("index builds");
    (ix, it)
}

/// Counting module (`dx.counting == true`) with BOTH an `ObjectExactCardinality(2, r_card, C)`
/// restriction AND 1,000 conditional `r_trans`-successors + transitive universal `∀r_trans.B`:
/// - `r_trans` uses `VirtUniv` (`0` stored `B(f_k(x))` clauses when there is no denial),
/// - `r_card` stays eager (materializes `∀r_card.D` and produces exact counting/equality
///   clashes identically to `SPARKLES_DL_VIRT_UNIV=0`),
/// - end-to-end `Classifier` parity holds between virtual and eager modes.
#[test]
fn counting_non_counted_transitive_role_uses_virt_univ_while_counted_role_stays_eager() {
    const N: usize = 1000;

    // Part 1: direct `dl_rules` stress test with `dx.counting == true`, `ObjectExactCardinality(2)`
    // on `r_card`, and 1,000 conditional `r_trans`-successors + transitive `∀r_trans.B`.
    let mut it = Interner::new();
    let r_trans_prop = ObjectProperty::new("urn:test:r_trans");
    let r_trans = it.role(RoleName::Object(r_trans_prop.clone()));
    let r_trans_inv = it.role(RoleName::Inverse(r_trans_prop));
    let r_card_prop = ObjectProperty::new("urn:test:r_card");
    let r_card = it.role(RoleName::Object(r_card_prop.clone()));
    let _r_card_inv = it.role(RoleName::Inverse(r_card_prop));

    let me = it.class(&cls("Ctx"));
    let b = it.class(&cls("B"));
    let c = it.class(&cls("C"));
    let d_fill = it.class(&cls("D"));
    let p1 = it.class(&cls("P1"));
    let p2 = it.class(&cls("P2"));
    let p3 = it.class(&cls("P3"));
    let u_trans = it.node(Node::Forall(r_trans, b));
    let u_card = it.node(Node::Forall(r_card, d_fill));
    let card_holder = it.class(&cls("CardMax2"));
    let h_guard = it.class(&cls("HGuard"));

    let mut ax = Axioms::default();
    ax.chains.push((vec![r_trans, r_trans], r_trans));
    ax.chains
        .push((vec![r_trans_inv, r_trans_inv], r_trans_inv));
    ax.subs.push((me, TOP));
    ax.subs.push((h_guard, u_trans));
    // Pairwise disjoint fillers for three counted `r_card`-successors to `C`, forcing a
    // counting/equality clash under `≤2 r_card.C` via `at_most` + `known`/`again` + `on_eq`.
    ax.disjoint.push(vec![p1, p2, p3]);
    for set in &mut ax.disjoint {
        set.sort_unstable();
    }

    let c1 = it.node(Node::Conj(c, p1));
    let c2 = it.node(Node::Conj(c, p2));
    let c3 = it.node(Node::Conj(c, p3));
    let ec1 = it.node(Node::Exist(r_card, c1));
    let ec2 = it.node(Node::Exist(r_card, c2));
    let ec3 = it.node(Node::Exist(r_card, c3));

    let mut hyp_map: FxHashMap<Ex, Ex> = FxHashMap::default();
    for ec in [ec1, ec2, ec3] {
        hyp_map.insert(ec, it.fresh_class());
    }

    let mut guards = Vec::with_capacity(N);
    let mut trans_exists = Vec::with_capacity(N);
    for k in 0..N {
        let g = it.class(&cls(&format!("TG{k}")));
        let f = it.class(&cls(&format!("TF{k}")));
        let e = it.node(Node::Exist(r_trans, f));
        hyp_map.insert(e, it.fresh_class());
        ax.subs.push((g, e));
        guards.push(g);
        trans_exists.push(e);
    }

    ax.dl = Some(Box::new(DlAx {
        hyp: hyp_map,
        counting: true,
        atmost: vec![(card_holder, 2, r_card, c)],
        ..DlAx::default()
    }));
    let ix = Index::build(&ax, &mut it, None, &|| false).expect("counting index builds");
    let dx = dix(&ix);
    assert!(dx.counting);
    assert!(dx.root.is_none());
    assert!(
        dx.virt_univ_role_safe(r_trans),
        "non-counted transitive role must be safe for VirtUniv under dx.counting"
    );
    assert!(
        dx.virt_univ_role_safe(r_trans_inv),
        "inverse of non-counted transitive role must also be safe"
    );
    assert!(
        !dx.virt_univ_role_safe(r_card),
        "counted role r_card must NOT be safe for VirtUniv"
    );
    assert!(dx.virt_univ_fun_safe(&ix, trans_exists[0]));
    assert!(!dx.virt_univ_fun_safe(&ix, ec1));

    // Saturate with 1,000 conditional r_trans edges + ∀r_trans.B + counted r_card edges + ∀r_card.D.
    // Use `with_clash = false` (2 r_card edges, satisfiable) and `with_clash = true` (3 distinct
    // r_card edges under `≤2 r_card.C` -> clash via `at_most` + `known`).
    let run_direct = |virt: bool, with_clash: bool| -> (NonFState, usize, usize, usize, usize) {
        with_virt_univ(virt, || {
            let run = DlRun::new(false, Default::default());
            let mut st = State {
                init: true,
                ..State::default()
            };
            let mut out = VirtSink::new(&run);

            // Unit universal `∀r_trans.B` and unit universal `∀r_card.D`.
            assert!(st.subs.insert(u_trans));
            sub(&ix, me, &mut st, u_trans, &mut out);
            assert!(st.subs.insert(u_card));
            sub(&ix, me, &mut st, u_card, &mut out);
            assert!(st.subs.insert(card_holder));
            sub(&ix, me, &mut st, card_holder, &mut out);

            // 1,000 conditional r_trans-successors: `TG_k(x) -> r_trans(x, e_k(x))`.
            for k in 0..N {
                derive(
                    &ix,
                    &mut st,
                    (
                        vec![Lit::x(guards[k])],
                        vec![Lit::rl(trans_exists[k], r_trans)],
                    ),
                    &mut out,
                );
            }

            // Counted r_card edges (2 satisfiable, or 3 pairwise-disjoint -> clash).
            let card_edges: &[Ex] = if with_clash {
                &[ec1, ec2, ec3]
            } else {
                &[ec1, ec2]
            };
            let q_card = dx.base; // qualified role `(r_card)_C`
            for &ec in card_edges {
                assert!(st.subs.insert(ec));
                sub(&ix, me, &mut st, ec, &mut out);
                // Supply qualified role literal `(r_card)_C(x, ec(x))` as `Pred` returns it.
                derive(
                    &ix,
                    &mut st,
                    (Vec::new(), vec![Lit::rl(ec, q_card)]),
                    &mut out,
                );
            }
            saturate_ctx(&ix, me, &mut st, &mut out, 256);

            let stats = run.virt_univ_stats();
            (
                non_f_semantic_state(&st),
                count_stored_f_clauses(&st, b),
                count_stored_f_clauses(&st, d_fill),
                stats.deferred_holders,
                stats.deferred_edges,
            )
        })
    };

    let (v_sat, v_trans_f, v_card_f, v_def_h, v_def_e) = run_direct(true, false);
    let (e_sat, e_trans_f, e_card_f, _, _) = run_direct(false, false);
    assert!(
        !v_sat.0,
        "2 r_card successors under <=2 must stay satisfiable"
    );
    assert_eq!(
        v_sat, e_sat,
        "virtual and eager counting runs must produce identical non-F state (satisfiable case)"
    );
    assert_eq!(
        v_trans_f, 0,
        "r_trans must store 0 B(f_k(x)) clauses in VirtUniv mode when there is no denial"
    );
    assert_eq!(
        e_trans_f, N,
        "eager mode materializes all {N} B(f_k(x)) clauses on r_trans"
    );
    assert!(
        v_card_f >= 2 && v_card_f == e_card_f,
        "r_card must stay eager and materialize D(ec(x)) identically (virt={v_card_f}, eager={e_card_f})"
    );
    assert!(v_def_h >= 1);
    assert_eq!(v_def_e, N);

    let (v_clash, v_clash_trans_f, _, _, _) = run_direct(true, true);
    let (e_clash, _, _, _, _) = run_direct(false, true);
    assert!(
        v_clash.0 && e_clash.0,
        "3 pairwise-disjoint C-successors under <=2 r_card.C must derive bottom in both modes"
    );
    assert_eq!(v_clash_trans_f, 0);

    // Part 2: end-to-end Classifier parity with `ObjectExactCardinality(2, r_card, C)` +
    // `TransitiveObjectProperty(r_trans)` + `∀r_trans.B` + 1,000 conditional `r_trans`-successors.
    let mut ofn = String::from(
        "TransitiveObjectProperty(:r_trans)\n\
         DisjointClasses(:P1 :P2 :P3)\n\
         SubClassOf(:Root ObjectExactCardinality(2 :r_card :C))\n\
         SubClassOf(:Root ObjectAllValuesFrom(:r_trans :B))\n\
         SubClassOf(:Root ObjectAllValuesFrom(:r_card :D))\n\
         SubClassOf(:ClashRoot :Root)\n\
         SubClassOf(:ClashRoot ObjectSomeValuesFrom(:r_card ObjectIntersectionOf(:C :P1)))\n\
         SubClassOf(:ClashRoot ObjectSomeValuesFrom(:r_card ObjectIntersectionOf(:C :P2)))\n\
         SubClassOf(:ClashRoot ObjectSomeValuesFrom(:r_card ObjectIntersectionOf(:C :P3)))\n\
         SubClassOf(:SatRoot :Root)\n\
         SubClassOf(:SatRoot ObjectSomeValuesFrom(:r_card ObjectIntersectionOf(:C :P1)))\n\
         SubClassOf(:SatRoot ObjectSomeValuesFrom(:r_card ObjectIntersectionOf(:C :P2)))\n",
    );
    for k in 0..N {
        ofn.push_str(&format!(
            "SubClassOf(:Root ObjectUnionOf(:Alt{k} ObjectSomeValuesFrom(:r_trans :F{k})))\n"
        ));
    }
    let axioms = parse_ofn(&ofn);

    // Verify `build_counting_index` marks `:r_trans` safe and `:r_card` unsafe.
    let (norm_ix, mut norm_it) = build_counting_index(&axioms);
    let norm_dx = dix(&norm_ix);
    assert!(norm_dx.counting);
    let rt_role = norm_it.role(RoleName::Object(ObjectProperty::new(
        "urn:test:countvirt:r_trans",
    )));
    let rc_role = norm_it.role(RoleName::Object(ObjectProperty::new(
        "urn:test:countvirt:r_card",
    )));
    assert!(norm_dx.virt_univ_role_safe(rt_role));
    assert!(!norm_dx.virt_univ_role_safe(rc_role));

    let v_res = classify_counting(&axioms, true, 1, None);
    let e_res = classify_counting(&axioms, false, 1, None);
    assert_eq!(taxonomy_signature(&v_res), taxonomy_signature(&e_res));
    assert!(
        v_res
            .taxonomy
            .is_unsatisfiable(&Class::new("urn:test:countvirt:ClashRoot")),
        "ClashRoot must be unsatisfiable under ObjectExactCardinality(2, r_card, C)"
    );
    assert!(
        !v_res
            .taxonomy
            .is_unsatisfiable(&Class::new("urn:test:countvirt:SatRoot")),
        "SatRoot must stay satisfiable"
    );
}

/// Interaction tests for role-hierarchy and inverse closure of `virt_univ_role_safe`:
/// - Subrole of a counted role (`r_sub ⊑ r_card`) MUST stay eager!
/// - Universal over a superrole of a counted role (`r_card ⊑ r_sup`) MUST stay eager!
/// - Diamond superrole of a subrole of a counted role (`r_sub2 ⊑ r_card`, `r_sub2 ⊑ r_diamond`)
///   MUST stay eager!
/// - Inverse of a counted role (`r_inv ≡ r_card⁻`) MUST stay eager!
/// - Unrelated transitive role (`r_trans`) stays safe and uses `VirtUniv`.
#[test]
fn counting_role_safety_subrole_superrole_diamond_and_inverse_stay_eager() {
    let ofn = "\
        SubObjectPropertyOf(:r_sub :r_card)\n\
        SubObjectPropertyOf(:r_card :r_sup)\n\
        SubObjectPropertyOf(:r_sub2 :r_card)\n\
        SubObjectPropertyOf(:r_sub2 :r_diamond)\n\
        InverseObjectProperties(:r_card :r_inv)\n\
        TransitiveObjectProperty(:r_trans)\n\
        DisjointClasses(:A :B)\n\
        DisjointClasses(:Q :B)\n\
        DisjointClasses(:D :TBad)\n\
        SubClassOf(ObjectIntersectionOf(:A :P) :Q)\n\
        SubClassOf(:SubClash ObjectMaxCardinality(1 :r_card owl:Thing))\n\
        SubClassOf(:SubClash ObjectSomeValuesFrom(:r_sub :A))\n\
        SubClassOf(:SubClash ObjectSomeValuesFrom(:r_sub :B))\n\
        SubClassOf(:SubClash ObjectAllValuesFrom(:r_sub :P))\n\
        SubClassOf(:SupUnivClash ObjectMaxCardinality(1 :r_card owl:Thing))\n\
        SubClassOf(:SupUnivClash ObjectSomeValuesFrom(:r_card :A))\n\
        SubClassOf(:SupUnivClash ObjectSomeValuesFrom(:r_card :D))\n\
        SubClassOf(:SupUnivClash ObjectAllValuesFrom(:r_sup :P))\n\
        SubClassOf(:SupUnivClash ObjectAllValuesFrom(:r_card :B))\n\
        SubClassOf(:SupParamodClash ObjectMaxCardinality(1 :r_card owl:Thing))\n\
        SubClassOf(:SupParamodClash ObjectSomeValuesFrom(:r_sub :A))\n\
        SubClassOf(:SupParamodClash ObjectSomeValuesFrom(:r_card :B))\n\
        SubClassOf(:SupParamodClash ObjectAllValuesFrom(:r_sup :P))\n\
        SubClassOf(:DiamondClash ObjectMaxCardinality(1 :r_card owl:Thing))\n\
        SubClassOf(:DiamondClash ObjectSomeValuesFrom(:r_sub2 :A))\n\
        SubClassOf(:DiamondClash ObjectSomeValuesFrom(:r_card :TBad))\n\
        SubClassOf(:DiamondClash ObjectAllValuesFrom(:r_diamond :D))\n\
        SubClassOf(:TransClash ObjectAllValuesFrom(:r_trans :D))\n\
        SubClassOf(:TransClash ObjectSomeValuesFrom(:r_trans ObjectSomeValuesFrom(:r_trans :TBad)))\n\
        SubClassOf(:TransSat ObjectMaxCardinality(1 :r_card owl:Thing))\n\
        SubClassOf(:TransSat ObjectSomeValuesFrom(:r_card :A))\n\
        SubClassOf(:TransSat ObjectAllValuesFrom(:r_trans :D))\n\
        SubClassOf(:TransSat ObjectSomeValuesFrom(:r_trans :A))\n\
        SubClassOf(:DisjTrigger ObjectUnionOf(:Opt1 :Opt2))\n\
    ";
    let axioms = parse_ofn(ofn);
    let (ix, mut it) = build_counting_index(&axioms);
    let dx = dix(&ix);
    assert!(dx.counting);

    let role = |it: &mut Interner, name: &str| {
        it.role(RoleName::Object(ObjectProperty::new(format!(
            "urn:test:countvirt:{name}"
        ))))
    };
    let r_sub = role(&mut it, "r_sub");
    let r_card = role(&mut it, "r_card");
    let r_sup = role(&mut it, "r_sup");
    let r_sub2 = role(&mut it, "r_sub2");
    let r_diamond = role(&mut it, "r_diamond");
    let r_inv = role(&mut it, "r_inv");
    let r_trans = role(&mut it, "r_trans");

    assert!(
        !dx.virt_univ_role_safe(r_card),
        "counted role must stay eager"
    );
    assert!(
        !dx.virt_univ_role_safe(r_sub),
        "subrole of counted role must stay eager"
    );
    assert!(
        !dx.virt_univ_role_safe(r_sup),
        "superrole of counted role must stay eager"
    );
    assert!(
        !dx.virt_univ_role_safe(r_sub2),
        "diamond subrole of counted role must stay eager"
    );
    assert!(
        !dx.virt_univ_role_safe(r_diamond),
        "diamond superrole of subrole of counted role must stay eager"
    );
    assert!(
        !dx.virt_univ_role_safe(r_inv),
        "inverse of counted role must stay eager"
    );
    assert!(
        dx.virt_univ_role_safe(r_trans),
        "unrelated transitive role must use VirtUniv"
    );

    let v1 = classify_counting(&axioms, true, 1, None);
    let e1 = classify_counting(&axioms, false, 1, None);
    let v4 = classify_counting(&axioms, true, 4, None);
    let e4 = classify_counting(&axioms, false, 4, None);

    let sig = taxonomy_signature(&e1);
    assert_eq!(
        taxonomy_signature(&v1),
        sig,
        "1-thread virtual vs eager mismatch"
    );
    assert_eq!(
        taxonomy_signature(&v4),
        sig,
        "4-thread virtual vs 1-thread eager mismatch"
    );
    assert_eq!(
        taxonomy_signature(&e4),
        sig,
        "4-thread eager vs 1-thread eager mismatch"
    );

    for must_unsat in [
        "SubClash",
        "SupUnivClash",
        "SupParamodClash",
        "DiamondClash",
        "TransClash",
    ] {
        assert!(
            v1.taxonomy
                .is_unsatisfiable(&Class::new(format!("urn:test:countvirt:{must_unsat}"))),
            "{must_unsat} must be derived unsatisfiable; unsat={:?}",
            sig.1
        );
    }
    assert!(
        !v1.taxonomy
            .is_unsatisfiable(&Class::new("urn:test:countvirt:TransSat")),
        "TransSat must stay satisfiable"
    );
}

/// Interaction test on a single context holding BOTH a counted role (`r_card` with
/// `ObjectExactCardinality(2, r_card, Shared)`) AND a non-counted transitive role (`r_trans`)
/// sharing the SAME successor context `:Shared`, plus:
/// - backward `Pred` with `RY` over `r_trans` (via `ObjectAllValuesFrom(ObjectInverseOf(:r_trans) :BackHit)`),
/// - role-disjointness (`DisjointObjectProperties`) on a non-counted safe role `:r_disj_self`,
/// - self-loop + minimum cardinality (`ne_of` in unrooted counting mode) staying eager.
#[test]
fn counting_same_context_mixed_roles_shared_target_rdis_and_ne_of_parity() {
    let ofn = "\
        TransitiveObjectProperty(:r_trans)\n\
        SubObjectPropertyOf(:r_disj_self :r_da)\n\
        SubObjectPropertyOf(:r_disj_self :r_db)\n\
        DisjointObjectProperties(:r_da :r_db)\n\
        DisjointClasses(:M1 :M2 :M3)\n\
        DisjointClasses(:B :BadB)\n\
        DisjointClasses(:LoopA :LoopB)\n\
        SubClassOf(:Shared ObjectAllValuesFrom(ObjectInverseOf(:r_trans) :BackHit))\n\
        SubClassOf(ObjectIntersectionOf(:Shared :B) :SharedHit)\n\
        SubClassOf(:SharedHit ObjectAllValuesFrom(ObjectInverseOf(:r_trans) :VirtDemandedHit))\n\
        SubClassOf(:MixedCtx ObjectExactCardinality(2 :r_card :Shared))\n\
        SubClassOf(:MixedCtx ObjectSomeValuesFrom(:r_card ObjectIntersectionOf(:Shared :M1)))\n\
        SubClassOf(:MixedCtx ObjectSomeValuesFrom(:r_card ObjectIntersectionOf(:Shared :M2)))\n\
        SubClassOf(:MixedCtx ObjectAllValuesFrom(:r_trans :B))\n\
        SubClassOf(:MixedCtx ObjectSomeValuesFrom(:r_trans :Shared))\n\
        SubClassOf(:MixedClash :MixedCtx)\n\
        SubClassOf(:MixedClash ObjectSomeValuesFrom(:r_trans ObjectSomeValuesFrom(:r_trans :BadB)))\n\
        SubClassOf(:RdisClash ObjectSomeValuesFrom(:r_disj_self :Shared))\n\
        SubClassOf(:LoopCtx ObjectHasSelf(:r_loop))\n\
        SubClassOf(:LoopCtx ObjectMinCardinality(2 :r_loop :LoopFill))\n\
        SubClassOf(:LoopCtx ObjectMaxCardinality(1 :r_loop :LoopFill))\n\
    ";
    let axioms = parse_ofn(ofn);
    let (ix, mut it) = build_counting_index(&axioms);
    let dx = dix(&ix);
    assert!(dx.counting);

    let role = |it: &mut Interner, name: &str| {
        it.role(RoleName::Object(ObjectProperty::new(format!(
            "urn:test:countvirt:{name}"
        ))))
    };
    let r_trans = role(&mut it, "r_trans");
    let r_card = role(&mut it, "r_card");
    let r_disj_self = role(&mut it, "r_disj_self");
    let r_loop = role(&mut it, "r_loop");

    assert!(
        dx.virt_univ_role_safe(r_trans),
        "r_trans must be VirtUniv-safe"
    );
    assert!(
        dx.virt_univ_role_safe(r_disj_self),
        "non-counted rdis role stays VirtUniv-safe with on_rl_rdis"
    );
    assert!(!dx.virt_univ_role_safe(r_card), "r_card must stay eager");
    assert!(
        !dx.virt_univ_role_safe(r_loop),
        "self-loop counted/ne_of role must stay eager"
    );

    let v1 = classify_counting(&axioms, true, 1, None);
    let e1 = classify_counting(&axioms, false, 1, None);
    let v4 = classify_counting(&axioms, true, 4, None);
    let e4 = classify_counting(&axioms, false, 4, None);

    let sig = taxonomy_signature(&e1);
    assert_eq!(
        taxonomy_signature(&v1),
        sig,
        "1-thread virtual vs eager mismatch"
    );
    assert_eq!(
        taxonomy_signature(&v4),
        sig,
        "4-thread virtual vs 1-thread eager mismatch"
    );
    assert_eq!(
        taxonomy_signature(&e4),
        sig,
        "4-thread eager vs 1-thread eager mismatch"
    );

    // Verify expected entailments on the mixed context and clashes.
    let mixed = Class::new("urn:test:countvirt:MixedCtx");
    let back_hit = Class::new("urn:test:countvirt:BackHit");
    let virt_hit = Class::new("urn:test:countvirt:VirtDemandedHit");
    assert!(
        v1.taxonomy.is_subclass(&mixed, &back_hit),
        "MixedCtx must entail BackHit via RY on r_trans"
    );
    assert!(
        v1.taxonomy.is_subclass(&mixed, &virt_hit),
        "MixedCtx must entail VirtDemandedHit via VirtUniv Hyp(B) + Pred replay over r_trans"
    );
    for must_unsat in ["MixedClash", "RdisClash", "LoopCtx"] {
        assert!(
            v1.taxonomy
                .is_unsatisfiable(&Class::new(format!("urn:test:countvirt:{must_unsat}"))),
            "{must_unsat} must be unsatisfiable; unsat={:?}",
            sig.1
        );
    }
    assert!(
        !v1.taxonomy
            .is_unsatisfiable(&Class::new("urn:test:countvirt:MixedCtx")),
        "MixedCtx must stay satisfiable"
    );
}

/// Verifies `DlIx::same_tables_with_stop`, `bytes_poll`, and `logical_bytes` track
/// `virt_univ_safe` so incremental classification invalidates kept contexts whenever a
/// role changes between VirtUniv-safe and eager-only.
#[test]
fn counting_virt_univ_safe_tracked_in_incremental_tables_and_memory_accounting() {
    let base_axioms = parse_ofn(
        "TransitiveObjectProperty(:r_trans)\n\
         SubClassOf(:A ObjectMaxCardinality(1 :r_card :C))\n\
         SubClassOf(:A ObjectAllValuesFrom(:r_trans :B))\n\
         SubClassOf(:A ObjectUnionOf(:Opt1 :Opt2))\n",
    );
    let (ix_old, _) = build_counting_index(&base_axioms);
    let dx_old = dix(&ix_old);
    assert!(dx_old.counting);
    assert!(dx_old.has_virt_univ_safe_role());
    assert!(
        dx_old.same_tables_with_stop(dx_old, &|| false) == Some(true),
        "identical counting tables must compare equal"
    );

    // Flip one entry of `virt_univ_safe` and verify `same_tables_with_stop` rejects reuse.
    let mut dx_flipped = DlIx {
        counting: true,
        base: dx_old.base,
        order: dx_old.order,
        quals: dx_old.quals.clone(),
        atmosts: dx_old.atmosts.clone(),
        lazy: dx_old.lazy.clone(),
        carry: dx_old.carry.clone(),
        virt_univ_safe: dx_old.virt_univ_safe.clone(),
        virt_univ_safe_any: dx_old.virt_univ_safe_any,
        self_of: dx_old.self_of.clone(),
        self_quals: dx_old.self_quals.clone(),
        self_atoms: dx_old.self_atoms.clone(),
        self_rows: dx_old.self_rows.clone(),
        ne_of: dx_old.ne_of.clone(),
        blockers: dx_old.blockers.clone(),
        skip_weaken: dx_old.skip_weaken.clone(),
        witnesses: dx_old.witnesses.clone(),
        ..DlIx::default()
    };
    let pos = dx_flipped
        .virt_univ_safe
        .iter()
        .position(|&b| b)
        .expect("at least one safe role");
    dx_flipped.virt_univ_safe[pos] = false;
    assert_eq!(
        dx_flipped.same_tables_with_stop(dx_old, &|| false),
        Some(false),
        "flipping virt_univ_safe must invalidate kept counting contexts"
    );

    // Memory accounting must include `virt_univ_safe`.
    let mut no_tick = |_: usize| -> Result<(), std::convert::Infallible> { Ok(()) };
    let with_safe = dx_old.bytes_poll(&mut no_tick).unwrap();
    let logical_with_safe = dx_old.logical_bytes();
    let mut dx_empty_safe = DlIx {
        virt_univ_safe: Vec::new(),
        ..DlIx::default()
    };
    let empty_bytes = dx_empty_safe.bytes_poll(&mut no_tick).unwrap();
    let empty_logical = dx_empty_safe.logical_bytes();
    dx_empty_safe.virt_univ_safe = vec![true; 64];
    assert_eq!(
        dx_empty_safe.bytes_poll(&mut no_tick).unwrap() - empty_bytes,
        dx_empty_safe.virt_univ_safe.capacity()
    );
    assert_eq!(dx_empty_safe.logical_bytes() - empty_logical, 64);
    assert!(with_safe >= logical_with_safe);
}

/// Regression test for P1-1:
/// - `DlIx::new` leaves `virt_univ_safe` unbuilt (no unbudgeted quadratic loop).
/// - `DlIx::build_virt_univ_safe` (called from `Index::build`) computes connected-component
///   safety in linear `O(V + E)` time on a 1,025-role zigzag hierarchy (`a_i ⊑ b_i`,
///   `a_i ⊑ b_{i+1}` for `i = 0..512`, plus an isolated safe role), pre-admits all retained
///   and temporary traversal buffers, refuses before allocation under a tight budget, polls
///   cancellation cooperatively, and guarantees release of temporary (and on error retained)
///   buffers on every exit path.
#[test]
fn build_virt_univ_safe_linear_zigzag_preadmit_and_cancellation() {
    use super::super::index::Halt;
    use std::cell::Cell;

    const PAIRS: usize = 512; // 512 `a_i` + 513 `b_i` = 1,025 zigzag roles
    let make_zigzag = || {
        let mut it = Interner::new();
        let mut b_roles = Vec::with_capacity(PAIRS + 1);
        for i in 0..=PAIRS {
            b_roles.push(it.role(RoleName::Object(ObjectProperty::new(format!(
                "urn:test:zigzag:b{i}"
            )))));
        }
        let mut a_roles = Vec::with_capacity(PAIRS);
        for i in 0..PAIRS {
            a_roles.push(it.role(RoleName::Object(ObjectProperty::new(format!(
                "urn:test:zigzag:a{i}"
            )))));
        }
        let r_free = it.role(RoleName::Object(ObjectProperty::new(
            "urn:test:zigzag:free",
        )));
        let c = it.class(&cls("C"));
        let card_holder = it.class(&cls("CardAtFarEnd"));

        let mut ax = Axioms::default();
        for i in 0..PAIRS {
            ax.role_subs.push((a_roles[i], b_roles[i]));
            ax.role_subs.push((a_roles[i], b_roles[i + 1]));
        }
        ax.subs.push((card_holder, TOP));
        // Seed unsafety at the far end of the 1,025-role zigzag chain (worst case for a
        // naive convergence loop).
        let dl_ax = DlAx {
            counting: true,
            atmost: vec![(card_holder, 1, b_roles[PAIRS], c)],
            ..DlAx::default()
        };
        ax.dl = Some(Box::new(dl_ax));
        (it, ax, a_roles, b_roles, r_free, card_holder, c)
    };

    let (mut it_build, ax, a_roles, b_roles, r_free, card_holder, c) = make_zigzag();
    let dl_ax = DlAx {
        counting: true,
        atmost: vec![(card_holder, 1, b_roles[PAIRS], c)],
        ..DlAx::default()
    };

    let ix = Index::build(&ax, &mut it_build, None, &|| false).expect("zigzag index builds");
    let dx_built = dix(&ix);
    assert!(dx_built.counting);
    assert!(dx_built.root.is_none());
    assert_eq!(ix.roles.sup.len(), 2 * PAIRS + 2); // 1,025 zigzag + 1 isolated
    for (i, &r) in b_roles.iter().enumerate() {
        assert!(
            !dx_built.virt_univ_role_safe(r),
            "zigzag role b_{i} must be marked unsafe"
        );
    }
    for (i, &r) in a_roles.iter().enumerate() {
        assert!(
            !dx_built.virt_univ_role_safe(r),
            "zigzag role a_{i} must be marked unsafe"
        );
    }
    assert!(
        dx_built.virt_univ_role_safe(r_free),
        "isolated role r_free must remain safe"
    );
    assert!(dx_built.has_virt_univ_safe_role());

    // `DlIx::new` must NOT run the safety closure eagerly.
    let fresh_dx = DlIx::new(&dl_ax, &[], &ix, it_build.nodes.len());
    assert!(fresh_dx.virt_univ_safe.is_empty());
    assert!(!fresh_dx.has_virt_univ_safe_role());

    // Direct `build_virt_univ_safe`: verify linear tick count and exact temporary buffer release.
    let v_count = ix.roles.sup.len();
    let e_count: usize = ix.roles.sup.iter().map(Vec::len).sum();
    let mut dx_lin = DlIx::new(&dl_ax, &[], &ix, it_build.nodes.len());
    let mut full_ticks = 0usize;
    let mut live_bytes = 0usize;
    let mut peak_bytes = 0usize;
    let retained = dx_lin
        .build_virt_univ_safe(
            &ix,
            &mut |n| {
                full_ticks += n;
                Ok(())
            },
            &mut |bytes, grow| {
                if grow {
                    live_bytes = live_bytes.checked_add(bytes).unwrap();
                    peak_bytes = peak_bytes.max(live_bytes);
                } else {
                    assert!(
                        live_bytes >= bytes,
                        "release {bytes} exceeded live {live_bytes}"
                    );
                    live_bytes -= bytes;
                }
                Ok(())
            },
        )
        .expect("linear build_virt_univ_safe succeeds");
    assert_eq!(retained, v_count);
    assert_eq!(
        live_bytes, retained,
        "all temporary traversal buffers must be released on exit"
    );
    assert!(
        peak_bytes > retained,
        "temporary stack/CSR traversal buffers must be pre-admitted (peak={peak_bytes}, retained={retained})"
    );
    assert!(
        full_ticks <= 20 * (v_count + e_count),
        "zigzag traversal must scale linearly in O(V+E): ticks={full_ticks}, V={v_count}, E={e_count}"
    );
    assert_eq!(dx_lin.virt_univ_safe, dx_built.virt_univ_safe);
    assert_eq!(dx_lin.virt_univ_safe_any, dx_built.virt_univ_safe_any);

    // Pre-admission refusal #1: refuse initial `safe + stack` grant before any allocation.
    let mut dx_ref0 = DlIx::new(&dl_ax, &[], &ix, it_build.nodes.len());
    let mut live0 = 0usize;
    let err0 = dx_ref0.build_virt_univ_safe(&ix, &mut |_| Ok(()), &mut |bytes, grow| {
        if grow {
            return Err(Halt::Memory(bytes));
        }
        live0 = live0.saturating_sub(bytes);
        Ok(())
    });
    assert!(matches!(err0, Err(Halt::Memory(_))));
    assert_eq!(live0, 0);
    assert!(dx_ref0.virt_univ_safe.is_empty());
    assert!(!dx_ref0.has_virt_univ_safe_role());

    // Pre-admission refusal #2: admit `safe + stack`, then refuse CSR buffers and verify
    // `safe + stack` are cleanly released on error.
    let seed_cap = v_count * std::mem::size_of::<bool>() + v_count * std::mem::size_of::<Role>();
    let mut dx_ref1 = DlIx::new(&dl_ax, &[], &ix, it_build.nodes.len());
    let mut live1 = 0usize;
    let err1 = dx_ref1.build_virt_univ_safe(&ix, &mut |_| Ok(()), &mut |bytes, grow| {
        if grow {
            let next = live1.saturating_add(bytes);
            if next > seed_cap {
                return Err(Halt::Memory(next));
            }
            live1 = next;
        } else {
            assert!(live1 >= bytes, "over-release {bytes} > {live1}");
            live1 -= bytes;
        }
        Ok(())
    });
    assert!(
        matches!(err1, Err(Halt::Memory(_))),
        "CSR allocation must refuse when budget only fits seed buffers"
    );
    assert_eq!(
        live1, 0,
        "already-admitted buffers must be released on CSR refusal"
    );
    assert!(dx_ref1.virt_univ_safe.is_empty());
    assert!(!dx_ref1.has_virt_univ_safe_role());

    // Cooperative cancellation polling: stop both early (before CSR) and mid-traversal
    // (after CSR is admitted), verifying `Halt::Stopped` and zero leaked admitted bytes.
    for cutoff in [1usize, full_ticks / 4, full_ticks / 2, full_ticks - 1] {
        let mut dx_cancel = DlIx::new(&dl_ax, &[], &ix, it_build.nodes.len());
        let mut seen_ticks = 0usize;
        let mut live_c = 0usize;
        let err_c = dx_cancel.build_virt_univ_safe(
            &ix,
            &mut |n| {
                seen_ticks += n;
                if seen_ticks >= cutoff {
                    Err(Halt::Stopped)
                } else {
                    Ok(())
                }
            },
            &mut |bytes, grow| {
                if grow {
                    live_c += bytes;
                } else {
                    assert!(live_c >= bytes, "over-release {bytes} > {live_c}");
                    live_c -= bytes;
                }
                Ok(())
            },
        );
        assert!(
            matches!(err_c, Err(Halt::Stopped)),
            "cutoff={cutoff} must stop cooperatively"
        );
        assert_eq!(
            live_c, 0,
            "cutoff={cutoff} must release all temporary and retained buffers on stop"
        );
        assert!(dx_cancel.virt_univ_safe.is_empty());
        assert!(!dx_cancel.has_virt_univ_safe_role());
    }

    // End-to-end `Index::build` pre-admission refusal and cancellation on the zigzag hierarchy.
    let (mut it_mem, ax_mem, ..) = make_zigzag();
    let tight_err = Index::build(&ax_mem, &mut it_mem, Some(1024), &|| false);
    assert!(
        matches!(tight_err, Err(Halt::Memory(_))),
        "tight memory limit must refuse Index::build on 1,025-role zigzag hierarchy"
    );

    let polls = Cell::new(0usize);
    let (mut it_stop, ax_stop, ..) = make_zigzag();
    let stop_err = Index::build(&ax_stop, &mut it_stop, None, &|| {
        let n = polls.get() + 1;
        polls.set(n);
        n >= 32
    });
    assert!(
        matches!(stop_err, Err(Halt::Stopped)),
        "stop predicate must cancel Index::build during zigzag build"
    );
}

/// Regression test for P1-2: exercises a wide-body `PredC` during `virt_record_demand`
/// (with zero reaching edges so `pred` is never entered) under both a tight work cap and
/// cooperative cancellation, across both `X`-literal bodies and non-`X` (`RY`) bodies,
/// asserting clean stop propagation through `pred_c` with `st.interrupted` and
/// `store.interrupted` set.
#[test]
fn virt_record_demand_meters_wide_body_pred_c_work_cap_and_cancellation() {
    use std::cell::Cell;

    const W: usize = METER_CHECK * 3;
    let mut it = Interner::new();
    let r_prop = ObjectProperty::new("urn:test:vrd:r");
    let r = it.role(RoleName::Object(r_prop.clone()));
    let _r_inv = it.role(RoleName::Inverse(r_prop));
    let r_card_prop = ObjectProperty::new("urn:test:vrd:r_card");
    let r_card = it.role(RoleName::Object(r_card_prop.clone()));
    let _r_card_inv = it.role(RoleName::Inverse(r_card_prop));

    let me = it.class(&cls("P"));
    let c = it.class(&cls("C"));
    let card_holder = it.class(&cls("CardHolder"));
    let target = it.fresh_class();
    let mut atoms = Vec::with_capacity(W);
    let mut ry_roles = Vec::with_capacity(W);
    for k in 0..W {
        atoms.push(it.class(&cls(&format!("VrdA{k}"))));
        ry_roles.push(it.role(RoleName::Object(ObjectProperty::new(format!(
            "urn:test:vrd:ry{k}"
        )))));
    }

    let mut ax = Axioms::default();
    ax.subs.push((me, TOP));
    ax.subs.push((card_holder, TOP));
    ax.dl = Some(Box::new(DlAx {
        counting: true,
        atmost: vec![(card_holder, 1, r_card, c)],
        ..DlAx::default()
    }));
    let ix = Index::build(&ax, &mut it, None, &|| false).expect("index builds");
    assert!(dix(&ix).virt_univ_role_safe(r));
    assert!(!dix(&ix).virt_univ_role_safe(r_card));

    let run = DlRun::new(false, Default::default());
    let wide_x_body: Vec<Lit> = atoms.iter().map(|&a| Lit::x(a)).collect();
    let wide_x_cid = run.table.push(Clause::new(wide_x_body, Vec::new()));
    assert_eq!(run.table.get(wide_x_cid).body().len(), W);
    let wide_ry_body: Vec<Lit> = ry_roles.iter().map(|&rk| Lit::ry(rk)).collect();
    let wide_ry_cid = run.table.push(Clause::new(wide_ry_body, Vec::new()));
    assert_eq!(run.table.get(wide_ry_cid).body().len(), W);

    // 1. Unbounded control: wide `X` body records all W demands and bills >= W / WORK_READS.
    let mut st_ok = State {
        init: true,
        ..State::default()
    };
    let mut out_ok = VirtSink::new(&run);
    assert!(pred_c(&ix, me, &mut st_ok, target, wide_x_cid, &mut out_ok));
    assert!(!out_ok.stopped());
    assert!(!st_ok.interrupted);
    assert!(!dl(&st_ok).unwrap().store.interrupted);
    assert_eq!(
        dl(&st_ok).unwrap().virt.as_deref().unwrap().demands.len(),
        W,
        "unbounded virt_record_demand must record every X body atom"
    );
    assert!(
        out_ok.work >= W / WORK_READS,
        "virt_record_demand must bill body literal reads (work={})",
        out_ok.work
    );

    // 2. Tight work cap on wide `X` body: stops mid-loop during `virt_record_demand`,
    // propagates through `pred_c`, and sets `st.interrupted` and `store.interrupted`.
    let mut st_cap = State {
        init: true,
        ..State::default()
    };
    let mut out_cap = VirtSink::new(&run).with_work_limit(4);
    assert!(pred_c(
        &ix,
        me,
        &mut st_cap,
        target,
        wide_x_cid,
        &mut out_cap
    ));
    assert!(
        out_cap.stopped(),
        "tight work cap must stop wide-body virt_record_demand"
    );
    assert!(
        out_cap.work > 4,
        "virt_record_demand must bill work before stopping (work={})",
        out_cap.work
    );
    assert!(st_cap.interrupted);
    assert!(dl(&st_cap).unwrap().store.interrupted);
    let recorded_cap = dl(&st_cap).unwrap().virt.as_deref().unwrap().demands.len();
    assert!(
        recorded_cap > 0 && recorded_cap < W,
        "work cap must stop virt_record_demand mid-loop (recorded={recorded_cap}, W={W})"
    );

    // 3. Tight work cap on wide non-`X` (`RY`) body: never calls `virt_admit`, yet still
    // meters every literal read and stops cleanly with interrupted flags set.
    let mut st_ry = State {
        init: true,
        ..State::default()
    };
    let mut out_ry = VirtSink::new(&run).with_work_limit(4);
    assert!(pred_c(
        &ix,
        me,
        &mut st_ry,
        target,
        wide_ry_cid,
        &mut out_ry
    ));
    assert!(out_ry.stopped());
    assert!(out_ry.work > 4);
    assert!(st_ry.interrupted);
    assert!(dl(&st_ry).unwrap().store.interrupted);

    // 4. Pure cooperative cancellation (no work limit): a sink whose `go_on()` flips false
    // mid-scan stops `virt_record_demand` cleanly and marks `st.interrupted` and
    // `store.interrupted`.
    struct CancelSink<'a> {
        inner: VirtSink<'a>,
        go_on_calls: Cell<usize>,
        cancel_at: usize,
    }
    impl Sink for CancelSink<'_> {
        fn send(&mut self, to: Ex, c: Concl) {
            self.inner.send(to, c);
        }
        fn me(&mut self, c: Concl) {
            self.inner.me(c);
        }
        fn busy(&self) -> bool {
            self.inner.busy()
        }
        fn core(&self, ix: &Index, e: Ex, out: &mut Vec<Ex>) {
            self.inner.core(ix, e, out);
        }
        fn dl(&self) -> &DlRun {
            self.inner.dl()
        }
        fn reserve_data(&mut self, bytes: usize) -> bool {
            self.inner.reserve_data(bytes)
        }
        fn release_data(&mut self, bytes: usize) {
            self.inner.release_data(bytes);
        }
        fn admit_dl(&mut self, bytes: usize) -> bool {
            if self.stopped() {
                return false;
            }
            self.inner.admit_dl(bytes)
        }
        fn commit_dl(&mut self, reserved: usize, actual: usize) {
            self.inner.commit_dl(reserved, actual);
        }
        fn worked(&mut self, n: usize) {
            self.inner.worked(n);
        }
        fn stopped(&self) -> bool {
            self.go_on_calls.get() >= self.cancel_at || self.inner.stopped()
        }
        fn go_on(&self) -> bool {
            let n = self.go_on_calls.get() + 1;
            self.go_on_calls.set(n);
            n < self.cancel_at && self.inner.go_on()
        }
    }

    let mut st_cancel = State {
        init: true,
        ..State::default()
    };
    let mut out_cancel = CancelSink {
        inner: VirtSink::new(&run),
        go_on_calls: Cell::new(0),
        cancel_at: 2,
    };
    assert!(pred_c(
        &ix,
        me,
        &mut st_cancel,
        target,
        wide_ry_cid,
        &mut out_cancel
    ));
    assert!(out_cancel.stopped());
    assert_eq!(out_cancel.go_on_calls.get(), 2);
    assert!(st_cancel.interrupted);
    assert!(dl(&st_cancel).unwrap().store.interrupted);
    assert!(
        out_cancel.inner.work < W / WORK_READS,
        "cancellation must stop wide RY body scan before scanning all {W} literals (work={})",
        out_cancel.inner.work
    );

    // 5. Pure cooperative cancellation on wide `X` body stops mid-loop before indexing all W.
    let mut st_cancel_x = State {
        init: true,
        ..State::default()
    };
    let mut out_cancel_x = CancelSink {
        inner: VirtSink::new(&run),
        go_on_calls: Cell::new(0),
        cancel_at: 2,
    };
    assert!(pred_c(
        &ix,
        me,
        &mut st_cancel_x,
        target,
        wide_x_cid,
        &mut out_cancel_x
    ));
    assert!(out_cancel_x.stopped());
    assert_eq!(out_cancel_x.go_on_calls.get(), 2);
    assert!(st_cancel_x.interrupted);
    assert!(dl(&st_cancel_x).unwrap().store.interrupted);
    let recorded_cancel_x = dl(&st_cancel_x)
        .unwrap()
        .virt
        .as_deref()
        .unwrap()
        .demands
        .len();
    assert!(
        recorded_cancel_x > 0 && recorded_cancel_x < W,
        "cancellation must stop wide X body scan mid-loop (recorded={recorded_cancel_x}, W={W})"
    );
}
