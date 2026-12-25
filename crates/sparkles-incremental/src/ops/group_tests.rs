use super::*;
use crate::compile::compile;
use crate::ops::Op;
use crate::pass::{Pass, Vis};
use crate::terms::Terms;
use sparkles_core::sparql;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::task::Control;

fn find_group_mut(n: &mut Node) -> Option<&mut Group> {
    match &mut n.op {
        Op::Group(g) => Some(g),
        Op::Project(p) => find_group_mut(&mut p.inner),
        Op::Filter(f) => find_group_mut(&mut f.inner),
        Op::Extend(e) => find_group_mut(&mut e.inner),
        Op::Distinct(d) => find_group_mut(&mut d.inner),
        _ => None,
    }
}

/// Directly invokes `Group::apply` (bypassing `Node::delta`) to verify both the
/// operator's own cancellation checks and weighted `COUNT` polling.
#[test]
fn group_apply_polls_cancellation_after_entry() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let parsed = sparql::parse_query(
        "PREFIX : <http://ex/> SELECT ?g (COUNT(*) AS ?c) WHERE { ?x :g ?g } GROUP BY ?g",
        None,
        &[],
    )
    .unwrap();
    let mut plan = compile(&parsed, None).unwrap();
    let group = find_group_mut(&mut plan.root).expect("Group operator");
    let vis = Vis::new(None, &snap);
    let mut terms = Terms::default();

    // 1. Pre-cancelled control aborts inside `Group::apply` itself.
    let ctl = Control::none();
    ctl.cancel.cancel();
    let mut pass = Pass::new(
        snap.clone(),
        None,
        &[],
        &[],
        &mut terms,
        &vis,
        None,
        &ctl,
        &plan.vars,
    );
    let one_row: Changes = vec![(
        vec![Id::from_i64(1).unwrap(); group.inner.schema.len()].into(),
        1,
    )];
    let err = group
        .apply(&mut pass, one_row)
        .expect_err("expected Cancelled inside Group::apply");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");

    // 2. Large weighted COUNT(*) batch polls `ctx.check()` inside weighted add & retract.
    let ok_ctl = Control::none();
    let mut pass = Pass::new(
        snap,
        None,
        &[],
        &[],
        &mut terms,
        &vis,
        None,
        &ok_ctl,
        &plan.vars,
    );
    let pos_rows: Changes = (0..5000i64)
        .map(|i| {
            let mut r = vec![Id::from_i64(i).unwrap(); group.inner.schema.len()];
            if let Some(Some(k)) = group.keys.first() {
                r[*k] = Id::from_i64(0).unwrap();
            }
            (r.into_boxed_slice(), 1)
        })
        .collect();
    let before_add = sparkles_core::sparql::ctx::CHECKS.with(|n| n.get());
    group.apply(&mut pass, pos_rows.clone()).unwrap();
    let add_checks = sparkles_core::sparql::ctx::CHECKS.with(|n| n.get()) - before_add;
    assert!(
        add_checks >= 5,
        "expected weighted COUNT(*) add_batch to poll ctx.check(), got {add_checks}"
    );

    let neg_rows: Changes = pos_rows.into_iter().map(|(r, _)| (r, -1)).collect();
    let before_ret = sparkles_core::sparql::ctx::CHECKS.with(|n| n.get());
    group.apply(&mut pass, neg_rows).unwrap();
    let ret_checks = sparkles_core::sparql::ctx::CHECKS.with(|n| n.get()) - before_ret;
    assert!(
        ret_checks >= 5,
        "expected weighted COUNT(*) retract to poll ctx.check(), got {ret_checks}"
    );
}

/// The loop that assigns the rows to their groups checks for cancellation as it goes.
#[test]
fn group_stops_between_the_rows_it_assigns() {
    use crate::ops::cancel_tests::{Run, assert_stops_within, change, stops};
    use crate::prov::Provenance;

    let q = "SELECT ?a (COUNT(*) AS ?c) WHERE { ?a <urn:p> ?x } GROUP BY ?a";
    let seen = |n: &Node| match &n.op {
        Op::Group(g) => Some(vec![g.slots.len()]),
        _ => None,
    };
    let init = stops(&change(&["p"], &[]), q, Provenance::None, Run::Init, seen);
    assert_stops_within(&init, 0, 0, "init");
    let delta = stops(&change(&[], &["p"]), q, Provenance::None, Run::Delta, seen);
    assert_stops_within(&delta, 0, 1, "delta");
}

/// Regression test: a large delta adding many distinct decimals to a single existing
/// group (including a delta that adds and then retracts those decimals in one `apply`)
/// must admit accumulator growth during the fold under a tight circuit budget backed
/// by a parent pool ledger, failing before allocating the full map.
#[test]
fn group_apply_admits_accumulator_growth_mid_fold_under_parent_budget() {
    use crate::budget::ViewBudget;
    use oxrdf::vocab::xsd;
    use oxrdf::{Literal, Term};
    use sparkles_core::sparql::pool::QueryPool;

    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let parsed = sparql::parse_query(
        "PREFIX : <http://ex/> SELECT ?g (SUM(?v) AS ?s) WHERE { ?x :g ?g ; :v ?v } GROUP BY ?g",
        None,
        &[],
    )
    .unwrap();
    let vis = Vis::new(None, &snap);
    let ctl = Control::none();
    let g_key = Id::from_i64(42).unwrap();

    let make_decimal_id = |terms: &mut Terms, i: i64| -> Id {
        let lit = Literal::new_typed_literal(format!("{i}.1"), xsd::DECIMAL);
        terms.intern(&snap, &Term::Literal(lit))
    };

    // Helper: compile plan and seed one existing group (?g = 42, ?v = 1.1).
    let seed_plan = |terms: &mut Terms| {
        let mut plan = compile(&parsed, None).unwrap();
        let (width, g_col, v_col) = {
            let group = find_group_mut(&mut plan.root).expect("Group operator");
            (
                group.inner.schema.len(),
                group.keys[0].expect("group key column"),
                group.aggs[0].column.flatten().expect("sum arg column"),
            )
        };
        let mut seed_row = vec![Id::from_i64(1).unwrap(); width];
        seed_row[g_col] = g_key;
        seed_row[v_col] = make_decimal_id(terms, 1);
        let mut seed_pass = Pass::new(
            snap.clone(),
            None,
            &[],
            &[],
            terms,
            &vis,
            None,
            &ctl,
            &plan.vars,
        );
        find_group_mut(&mut plan.root)
            .expect("Group operator")
            .apply(&mut seed_pass, vec![(seed_row.into_boxed_slice(), 1)])
            .unwrap();
        plan
    };

    let limit = 16 << 10;

    // 1. Positive-only delta of 4,000 distinct decimals to the single existing group.
    // Without mid-fold accumulator admission, `RetractableSum` allocates the whole >130 KiB
    // hash table before the final `sync_op_state`.
    {
        let mut terms = Terms::default();
        let mut plan = seed_plan(&mut terms);
        let plan_vars = plan.vars.clone();
        let group = find_group_mut(&mut plan.root).expect("Group operator");
        let g_col = group.keys[0].expect("group key column");
        let v_col = group.aggs[0].column.flatten().expect("sum arg column");
        let delta: Changes = (10..4_010i64)
            .map(|i| {
                let mut r = vec![Id::from_i64(i).unwrap(); group.inner.schema.len()];
                r[g_col] = g_key;
                r[v_col] = make_decimal_id(&mut terms, i);
                (r.into_boxed_slice(), 1)
            })
            .collect();

        let pool = QueryPool::new(limit);
        let budget = ViewBudget::new(Some(limit), Some(pool.work_parent()));
        let initial_bytes = group.bytes();
        budget.try_set_state(initial_bytes).unwrap();

        let mut pass = Pass::new(
            snap.clone(),
            None,
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &plan_vars,
        );
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        pass.max_memory_bytes = Some(limit);

        let err = group
            .apply(&mut pass, delta)
            .expect_err("expected tight parent-backed budget refusal mid-fold");
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(b)
                    if matches!(b.kind, sparkles_core::BudgetKind::Memory | sparkles_core::BudgetKind::ServerMemory)
            ),
            "expected Memory/ServerMemory budget error, got {err:?}"
        );
        assert!(
            group.bytes() <= limit,
            "accumulator allocated {} bytes past {limit}-byte budget before refusal",
            group.bytes()
        );
    }

    // 2. Add-then-retract delta in one `apply` call: adds 4,000 distinct decimals (+1)
    // and retracts 3,995 of them (-1). Final state would fit under 1 KiB, so only
    // mid-fold admission / per-chunk reconciliation catches the intermediate peak.
    {
        let mut terms = Terms::default();
        let mut plan = seed_plan(&mut terms);
        let plan_vars = plan.vars.clone();
        let group = find_group_mut(&mut plan.root).expect("Group operator");
        let g_col = group.keys[0].expect("group key column");
        let v_col = group.aggs[0].column.flatten().expect("sum arg column");
        let mut delta: Changes = Vec::with_capacity(7_995);
        for i in 10..4_010i64 {
            let mut r = vec![Id::from_i64(i).unwrap(); group.inner.schema.len()];
            r[g_col] = g_key;
            r[v_col] = make_decimal_id(&mut terms, i);
            delta.push((r.into_boxed_slice(), 1));
        }
        for i in 15..4_010i64 {
            let mut r = vec![Id::from_i64(i).unwrap(); group.inner.schema.len()];
            r[g_col] = g_key;
            r[v_col] = make_decimal_id(&mut terms, i);
            delta.push((r.into_boxed_slice(), -1));
        }

        let pool = QueryPool::new(limit);
        let budget = ViewBudget::new(Some(limit), Some(pool.work_parent()));
        budget.try_set_state(group.bytes()).unwrap();

        let mut pass = Pass::new(
            snap.clone(),
            None,
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &plan_vars,
        );
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        pass.max_memory_bytes = Some(limit);

        let err = group
            .apply(&mut pass, delta)
            .expect_err("expected add-then-retract peak to refuse during positive fold");
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(b)
                    if matches!(b.kind, sparkles_core::BudgetKind::Memory | sparkles_core::BudgetKind::ServerMemory)
            ),
            "expected Memory/ServerMemory budget error, got {err:?}"
        );
        assert!(
            group.bytes() <= limit,
            "add-then-retract accumulator allocated {} bytes past {limit}-byte budget",
            group.bytes()
        );
    }
}

/// Regression for round-3 P2-1 and P2-3: `Group::load` must reject duplicate group
/// keys before `push_group` (preventing un-admitted 4->8 bucket growth and duplicate
/// slots), check encoded key/output row widths before allocating, and pre-admit valid
/// row buffers before decoding them.
#[test]
fn group_load_rejects_duplicate_keys_and_validates_admits_rows() {
    use crate::budget::ViewBudget;
    use sparkles_core::sparql::pool::QueryPool;

    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let parsed = sparql::parse_query(
        "PREFIX : <http://ex/> SELECT ?g (COUNT(*) AS ?c) WHERE { ?x :g ?g } GROUP BY ?g",
        None,
        &[],
    )
    .unwrap();

    let make_group = || {
        let mut plan = compile(&parsed, None).unwrap();
        find_group_mut(&mut plan.root)
            .expect("Group operator")
            .clone()
    };

    let g_ids = [
        Id::from_i64(1).unwrap(),
        Id::from_i64(2).unwrap(),
        Id::from_i64(3).unwrap(),
    ];
    let c1 = Id::from_i64(1).unwrap();
    let write_count_group = |w: &mut Writer, key: &[Id], out: Option<&[Id]>| {
        w.row(key).unwrap();
        w.i64(1);
        match out {
            Some(o) => {
                w.u64(1);
                w.row(o).unwrap();
            }
            None => w.u64(0),
        }
        // Running::save_group for COUNT(*) writes a single u64 count.
        w.u64(1);
    };

    // 1. Measure exact bytes of 3 distinct groups (fills the 4-bucket index: len == 3, cap == 3).
    let terms = Terms::default();
    let mut w3 = Writer::new(&snap, &terms);
    w3.u64(GROUP_STATE_VERSION);
    w3.u64(3);
    for &g in &g_ids {
        write_count_group(&mut w3, &[g], Some(&[g, c1]));
    }
    let body3 = w3.finish();

    let mut baseline = make_group();
    let mut load_terms = Terms::default();
    let mut r = Reader::new(&body3, &snap, &mut load_terms).unwrap();
    baseline.load(&mut r).unwrap();
    assert_eq!(baseline.slots.len(), 3);
    assert_eq!(baseline.index.len(), 3);
    assert_eq!(baseline.index.capacity(), 3);
    let alloc_4 = baseline.index.allocation_size();
    let bytes_3 = baseline.bytes();

    // 2. Duplicate 4th group key immediately after the 4-bucket index fills, under a
    // budget fitting only the 3-group allocation (plus Reader's id table + one key row).
    let mut w_dup = Writer::new(&snap, &terms);
    w_dup.u64(GROUP_STATE_VERSION);
    w_dup.u64(4);
    for &g in &g_ids {
        write_count_group(&mut w_dup, &[g], Some(&[g, c1]));
    }
    write_count_group(&mut w_dup, &[g_ids[0]], Some(&[g_ids[0], c1]));
    let body_dup = w_dup.finish();

    // Reader id table holds 4 entries (UNDEF + 3 ints) -> Vec cap 4 = 32 B.
    // Budget admits 3 groups + id table + the 8-byte decoded key row, well below an 8-bucket resize.
    let dup_limit = bytes_3 + 32 + 8;
    let pool = QueryPool::new(dup_limit);
    let budget = ViewBudget::new(Some(dup_limit), Some(pool.work_parent()));
    let mut dup_group = make_group();
    let mut load_terms = Terms::default();
    let mut r =
        Reader::with_budget(&body_dup, &snap, &mut load_terms, Some(budget.handle())).unwrap();
    let err = dup_group
        .load(&mut r)
        .expect_err("duplicate group key must be rejected");
    assert!(matches!(err, Error::Corrupt(_)), "got {err:?}");
    assert_eq!(
        dup_group.index.allocation_size(),
        alloc_4,
        "duplicate group key must not grow a full 4-bucket index"
    );
    assert_eq!(
        dup_group.slots.len(),
        3,
        "duplicate group key must not append a fourth slot"
    );
    drop(r);
    budget.clear_state();
    drop(budget);
    assert_eq!(pool.granted(), 0);

    // 3. Valid group key row under a budget that refuses before allocating the key row.
    let mut w_one = Writer::new(&snap, &terms);
    w_one.u64(GROUP_STATE_VERSION);
    w_one.u64(1);
    write_count_group(&mut w_one, &[g_ids[0]], Some(&[g_ids[0], c1]));
    let body_one = w_one.finish();

    // Reader id table for 1 unique id needs 32 B; allow 35 B so the 8-byte key row refuses.
    let tight_pool = QueryPool::new(35);
    let tight_budget = ViewBudget::new(Some(35), Some(tight_pool.work_parent()));
    let mut tight_group = make_group();
    let mut load_terms = Terms::default();
    let mut r = Reader::with_budget(
        &body_one,
        &snap,
        &mut load_terms,
        Some(tight_budget.handle()),
    )
    .unwrap();
    let err = tight_group
        .load(&mut r)
        .expect_err("budget below key row size must refuse before allocating row");
    assert!(matches!(err, Error::BudgetExceeded(_)), "got {err:?}");
    assert_eq!(tight_group.slots.len(), 0);
    drop(r);
    tight_budget.clear_state();
    drop(tight_budget);
    assert_eq!(tight_pool.granted(), 0);

    // 4. Wrong-width key row (oversized width 65_536) and wrong-width output row (width 3
    // instead of 2) must fail with Error::Corrupt before budget admission or allocation.
    let mut w_bad_key = Writer::new(&snap, &terms);
    w_bad_key.u64(GROUP_STATE_VERSION);
    w_bad_key.u64(1);
    w_bad_key.u64(65_536);
    let body_bad_key = w_bad_key.finish();

    let tiny_pool = QueryPool::new(64);
    let tiny_budget = ViewBudget::new(Some(64), Some(tiny_pool.work_parent()));
    let mut bad_key_group = make_group();
    let mut load_terms = Terms::default();
    let mut r = Reader::with_budget(
        &body_bad_key,
        &snap,
        &mut load_terms,
        Some(tiny_budget.handle()),
    )
    .unwrap();
    let err = bad_key_group
        .load(&mut r)
        .expect_err("oversized group key width must fail with Corrupt");
    assert!(matches!(err, Error::Corrupt(_)), "got {err:?}");
    drop(r);
    tiny_budget.clear_state();
    drop(tiny_budget);
    assert_eq!(tiny_pool.granted(), 0);

    let mut w_bad_out = Writer::new(&snap, &terms);
    w_bad_out.u64(GROUP_STATE_VERSION);
    w_bad_out.u64(1);
    w_bad_out.row(&[g_ids[0]]).unwrap();
    w_bad_out.i64(1);
    w_bad_out.u64(1);
    w_bad_out.row(&[g_ids[0], c1, c1]).unwrap();
    let body_bad_out = w_bad_out.finish();

    let out_pool = QueryPool::new(128);
    let out_budget = ViewBudget::new(Some(128), Some(out_pool.work_parent()));
    let mut bad_out_group = make_group();
    let mut load_terms = Terms::default();
    let mut r = Reader::with_budget(
        &body_bad_out,
        &snap,
        &mut load_terms,
        Some(out_budget.handle()),
    )
    .unwrap();
    let err = bad_out_group
        .load(&mut r)
        .expect_err("wrong-width output row must fail with Corrupt");
    assert!(matches!(err, Error::Corrupt(_)), "got {err:?}");
    assert_eq!(bad_out_group.slots.len(), 0);
    drop(r);
    out_budget.clear_state();
    drop(out_budget);
    assert_eq!(out_pool.granted(), 0);
}
