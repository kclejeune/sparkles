use super::*;
use sparkles_core::store::{Store, StoreOptions};

const KEY: u64 = 1000;
const FIRST: u64 = 1001;
const REST: u64 = 1002;
const NIL: u64 = 1003;
const TYPE: u64 = 1004;
const ID: u64 = 1005;
const SAME: u64 = 1006;
const PERSON: u64 = 2000;
const LIST: u64 = 3000;

fn atom(s: Slot, p: Slot, o: Slot) -> Atom {
    Atom { s, p, o }
}

/// `prp-key` for one key property, without its `notEqual`:
/// `(?c hasKey ?l) (?l first ?p) (?l rest nil) (?x type ?c) (?x ?p ?z) (?y type ?c)
/// (?y ?p ?z) -> (?x sameAs ?y)`.
fn key_rule() -> CRule {
    use Slot::{Const, Var};
    let (c, l, p, x, z, y) = (Var(0), Var(1), Var(2), Var(3), Var(4), Var(5));
    CRule {
        name: "key".into(),
        nvars: 6,
        builtins: vec![],
        atoms: vec![
            atom(c, Const(KEY), l),
            atom(l, Const(FIRST), p),
            atom(l, Const(REST), Const(NIL)),
            atom(x, Const(TYPE), c),
            atom(x, p, z),
            atom(y, Const(TYPE), c),
            atom(y, p, z),
        ],
        head: vec![CHead::Triple(x, Const(SAME), y)],
    }
}

/// A keyed class of `members` individuals, two of them with one key value, beside 60
/// classes of five members and 40 properties of 200 facts, so that the average class
/// is small and the average property is not.
fn key_graph(members: u64) -> Graph {
    key_graph_in(members, usize::MAX)
}

/// [`key_graph`] with its facts added `batch` at a time, each batch a run of its own.
fn key_graph_in(members: u64, batch: usize) -> Graph {
    let mut g = Graph::default();
    let mut ts: Vec<Triple> = vec![[PERSON, KEY, LIST], [LIST, FIRST, ID], [LIST, REST, NIL]];
    for i in 0..members {
        ts.push([10_000 + i, TYPE, PERSON]);
        ts.push([10_000 + i, ID, 50_000 + i.min(members - 2)]);
    }
    for c in 0..60 {
        for i in 0..5 {
            ts.push([20_000 + c * 5 + i, TYPE, 2001 + c]);
        }
    }
    for p in 0..40 {
        for i in 0..200 {
            ts.push([30_000 + i, 4000 + p, 60_000 + i]);
        }
    }
    for chunk in ts.chunks(batch.min(ts.len())) {
        g.add_batch(chunk.iter().copied());
    }
    g
}

/// The same facts plan the same way however they fall into runs, as the greedy
/// planner's statistics follow the facts and not the runs.
#[test]
fn sampled_orders_follow_the_facts_not_the_runs() {
    let r = key_rule();
    let whole = key_graph(400);
    let ranges = vec![(0, whole.len()); r.atoms.len()];
    let (steps, by_sample) = plan(&whole, &r, &ranges).unwrap();
    assert!(by_sample);
    for batch in [97, 1000, 5000] {
        let split = key_graph_in(400, batch);
        assert_eq!(split.len(), whole.len());
        let (other, by_sample) = plan(&split, &r, &ranges).unwrap();
        assert!(by_sample, "batches of {batch}");
        assert_eq!(atom_order(&other), atom_order(&steps), "batches of {batch}");
        // and a part of the facts, which cuts the runs of the whole graph
        let part = vec![(0, 5000); r.atoms.len()];
        assert_eq!(
            plan(&split, &r, &part).map(|p| atom_order(&p.0)),
            plan(&whole, &r, &part).map(|p| atom_order(&p.0)),
            "batches of {batch}"
        );
    }
}

fn position(steps: &[Step], a: usize) -> usize {
    atom_order(steps).iter().position(|&x| x == a).unwrap()
}

/// (candidate rows visited, derived facts) of a plan.
fn evaluate(g: &Graph, r: &CRule, steps: &[Step]) -> (u64, Vec<Triple>) {
    let t = Terms::new(Store::in_memory(StoreOptions::default()).snapshot());
    let abort = AtomicBool::new(false);
    let budget = Budget::unlimited();
    let mut ev = Eval::new(
        g,
        &t,
        r,
        steps,
        g.len(),
        &abort,
        None,
        usize::MAX,
        Mode::New,
        &budget,
    );
    ev.run(0, &mut vec![0u64; r.nvars], None);
    let rows = ev.stats[0];
    let mut out = ev.take_out().0;
    out.sort_unstable();
    (rows, out)
}

/// The greedy order joins the keyed class with itself before it reads a key value,
/// and the sampled order reads the key value of each member first. Both derive the
/// same facts, and the sampled order visits a small share of the rows.
#[test]
fn a_key_is_read_before_the_class_is_joined_with_itself() {
    let members = 400;
    let g = key_graph(members);
    let r = key_rule();
    let ranges = vec![(0, g.len()); r.atoms.len()];
    let greedy = super::super::plan(&r, &ranges, Some(&g)).unwrap();
    assert!(
        position(&greedy, 5) < position(&greedy, 4) && position(&greedy, 5) < position(&greedy, 6),
        "the greedy order no longer joins the class with itself: {greedy:?}"
    );
    let (sampled, by_sample) = plan(&g, &r, &ranges).unwrap();
    assert!(by_sample, "{sampled:?}");
    // each member's key value, then the other holder of the value, then its class
    assert!(position(&sampled, 4) < position(&sampled, 6));
    assert!(position(&sampled, 6) < position(&sampled, 5), "{sampled:?}");
    let (greedy_rows, greedy_out) = evaluate(&g, &r, &greedy);
    let (sampled_rows, sampled_out) = evaluate(&g, &r, &sampled);
    let mut cache = Samples::new(&g, None);
    let mut walk = Walk {
        g: &g,
        rule: &r,
        ranges: &ranges,
        cache: &mut cache,
        limit: PROBES,
        spent: false,
    };
    let (_, estimate) = walk.run(Some(&atom_order(&sampled)), SAMPLE);
    let (_, greedy_estimate) = walk.run(Some(&atom_order(&greedy)), SAMPLE);
    assert!(!walk.spent);
    eprintln!(
        "key join sampled estimate {estimate} actual {sampled_rows}, greedy estimate {greedy_estimate} actual {greedy_rows}"
    );
    assert!((estimate - sampled_rows as f64).abs() <= 0.1 * sampled_rows as f64);
    assert!(plan_cached(&g, &r, &ranges, &mut cache, PROBES).unwrap().1);
    let n = cache.probes.len();
    assert!(plan_cached(&g, &r, &ranges, &mut cache, PROBES).unwrap().1);
    assert_eq!(cache.probes.len(), n);
    assert_eq!(greedy_out, sampled_out);
    // each member with itself, and the two that share a value with each other
    assert_eq!(sampled_out.len(), members as usize + 2);
    assert!(greedy_rows >= members * members, "{greedy_rows}");
    assert!(sampled_rows < 8 * members, "{sampled_rows}");
    // the same graph plans the same way each time
    assert_eq!(
        atom_order(&plan(&g, &r, &ranges).unwrap().0),
        atom_order(&sampled)
    );
}

/// Bodies of two atoms keep the greedy order, and so does a body whose sampled order
/// is not clearly cheaper.
#[test]
fn the_greedy_order_stays_without_a_clear_saving() {
    use Slot::{Const, Var};
    let g = key_graph(50);
    let two = CRule {
        name: "two".into(),
        nvars: 3,
        builtins: vec![],
        atoms: vec![
            atom(Var(0), Const(TYPE), Const(PERSON)),
            atom(Var(0), Const(ID), Var(1)),
        ],
        head: vec![CHead::Triple(Var(0), Const(SAME), Var(0))],
    };
    let ranges = vec![(0, g.len()); 2];
    let (steps, by_sample) = plan(&g, &two, &ranges).unwrap();
    assert!(!by_sample);
    assert_eq!(
        atom_order(&steps),
        atom_order(&super::super::plan(&two, &ranges, Some(&g)).unwrap())
    );
    // a chain whose atoms all have one match per binding: any order costs the same
    let chain = CRule {
        name: "chain".into(),
        nvars: 3,
        builtins: vec![],
        atoms: vec![
            atom(Var(0), Const(4000), Var(1)),
            atom(Var(0), Const(4001), Var(1)),
            atom(Var(0), Const(4002), Var(2)),
        ],
        head: vec![CHead::Triple(Var(0), Const(SAME), Var(2))],
    };
    let ranges = vec![(0, g.len()); 3];
    let (steps, by_sample) = plan(&g, &chain, &ranges).unwrap();
    assert!(!by_sample);
    assert_eq!(
        atom_order(&steps),
        atom_order(&super::super::plan(&chain, &ranges, Some(&g)).unwrap())
    );
}

/// An order that would need an order over the whole tier that the greedy order does
/// not need is not taken.
#[test]
fn no_order_over_the_whole_tier_is_added() {
    let g = key_graph(400);
    let r = key_rule();
    let ranges = vec![(0, g.len()); r.atoms.len()];
    let (steps, _) = plan(&g, &r, &ranges).unwrap();
    let greedy = super::super::plan(&r, &ranges, Some(&g)).unwrap();
    let (s, o) = index_needs(&r, &steps);
    let (gs, go) = index_needs(&r, &greedy);
    assert!((!s || gs) && (!o || go));
}

#[test]
fn live_samples_after_deletions_ignore_dead_members() {
    let r = key_rule();
    for batch in [usize::MAX, 97, 5000] {
        let mut g = key_graph_in(400, batch);
        let ranges = vec![(0, g.len()); r.atoms.len()];
        assert!(g.kill(&[10_399, TYPE, PERSON]).unwrap());
        let (steps, by_sample) = plan(&g, &r, &ranges).unwrap();
        assert!(by_sample, "batches of {batch}");
        let greedy = super::super::plan(&r, &ranges, Some(&g)).unwrap();
        assert_eq!(evaluate(&g, &r, &steps).1, evaluate(&g, &r, &greedy).1);
        assert_eq!(evaluate(&g, &r, &steps).1.len(), 399);
    }
}

/// A plan that runs out of probes, or whose probes the memory budget cannot hold,
/// keeps the greedy order, and the budget is charged nothing once the plan is made.
#[test]
fn a_plan_out_of_probes_or_memory_keeps_the_greedy_order() {
    let r = key_rule();
    let mut g = key_graph(400);
    let ranges = vec![(0, g.len()); r.atoms.len()];
    let greedy = atom_order(&super::super::plan(&r, &ranges, Some(&g)).unwrap());
    assert!(plan(&g, &r, &ranges).unwrap().1);
    let (steps, by_sample) = plan_within(&g, &r, &ranges, 20).unwrap();
    assert!(!by_sample);
    assert_eq!(atom_order(&steps), greedy);
    // a budget with room for the graph and for ten probes
    let used = g.budget().used();
    let budget = Budget::new(Some(g.heap_bytes() + 10 * PROBE_BYTES));
    g.set_budget(&budget).unwrap();
    let before = budget.used();
    let (steps, by_sample) = plan(&g, &r, &ranges).unwrap();
    assert!(!by_sample, "used {used} of {before}");
    assert_eq!(atom_order(&steps), greedy);
    assert_eq!(budget.used(), before);
    // and with room for all of them the plan is the sampled one, and its probes'
    // charge is released
    let budget = Budget::new(Some(g.heap_bytes() + PROBES * PROBE_BYTES));
    g.set_budget(&budget).unwrap();
    let before = budget.used();
    assert!(plan(&g, &r, &ranges).unwrap().1);
    assert_eq!(budget.used(), before);
    assert!(budget.peak() > before);
}

/// Costs that overflowed, or that are not numbers, never replace the greedy order.
#[test]
fn costs_that_overflowed_keep_the_greedy_order() {
    assert!(saves(10.0, 20.0));
    assert!(saves(0.0, 1.0));
    assert!(!saves(10.0, 19.0));
    // the product of many large fanouts, in both orders or in one
    assert!(!saves(f64::INFINITY, f64::INFINITY));
    assert!(!saves(1.0, f64::INFINITY));
    assert!(!saves(f64::INFINITY, 1.0));
    // infinity times a fanout of zero
    assert!(!saves(f64::NAN, 1.0));
    assert!(!saves(1.0, f64::NAN));
    assert!(!saves(f64::NAN, f64::NAN));
}

/// A variable that a builtin binds and an atom also holds makes the order matter,
/// and such a rule keeps the greedy order. A builtin that only tests its
/// arguments, or whose result goes to the head alone, does not.
#[test]
fn a_rule_whose_order_matters_keeps_the_greedy_order() {
    use Slot::{Const, Var};
    let builtin = |kind: BuiltinKind, args: Vec<Slot>| {
        let var = |i: usize| match args[i] {
            Var(v) => Some(v),
            _ => None,
        };
        CBuiltin {
            origin: 0,
            kind,
            inputs: kind
                .input_positions(args.len())
                .into_iter()
                .filter_map(var)
                .collect(),
            outputs: kind
                .output_positions(args.len())
                .into_iter()
                .filter_map(var)
                .collect(),
            args: args.clone(),
            regex: None,
        }
    };
    let mut r = key_rule();
    assert!(!order_matters(&r));
    // a test of two bound variables
    r.builtins = vec![builtin(BuiltinKind::NotEqual, vec![Var(3), Var(5)])];
    assert!(!order_matters(&r));
    // The first atom supplying the list binds the class at the same time.
    r.builtins = vec![builtin(BuiltinKind::Sum, vec![Var(1), Const(1), Var(0)])];
    // The list also occurs in first/rest atoms, so this is unsafe.
    assert!(order_matters(&r));
    let mut check = key_rule();
    check.atoms.truncate(1);
    check.builtins = vec![builtin(BuiltinKind::Sum, vec![Var(1), Const(1), Var(0)])];
    assert!(!order_matters(&check));
    // a sum that goes to a variable of the head alone
    r.nvars = 7;
    r.builtins = vec![builtin(BuiltinKind::Sum, vec![Var(4), Const(1), Var(6)])];
    assert!(!order_matters(&r));
    let g = key_graph(400);
    let ranges = vec![(0, g.len()); r.atoms.len()];
    assert!(plan(&g, &r, &ranges).unwrap().1);
    // two builtins that bind one variable
    r.builtins
        .push(builtin(BuiltinKind::Sum, vec![Var(4), Const(2), Var(6)]));
    assert!(order_matters(&r));
    // a sum that an atom reads: the key value of `?y` is the sum
    r.nvars = 6;
    r.builtins = vec![builtin(BuiltinKind::Sum, vec![Var(3), Const(1), Var(4)])];
    assert!(order_matters(&r));
    let (steps, by_sample) = plan(&g, &r, &ranges).unwrap();
    assert!(!by_sample);
    assert_eq!(
        atom_order(&steps),
        atom_order(&super::super::plan(&r, &ranges, Some(&g)).unwrap())
    );
}

#[test]
fn steps_follow_the_order_and_place_builtins_early() {
    let r = key_rule();
    let ranges: Vec<(u32, u32)> = (0..7).map(|i| (i, i + 10)).collect();
    let order = [3, 0, 1, 2, 4, 6, 5];
    let steps = steps_in_order(&r, &ranges, &order).unwrap();
    assert_eq!(atom_order(&steps), order);
    for s in &steps {
        let Step::Atom { atom, lo, hi } = *s else {
            panic!("a builtin in a rule without one");
        };
        assert_eq!((lo, hi), ranges[atom]);
    }
}
