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
