use super::*;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use std::sync::Arc;

pub(crate) const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub(crate) const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
pub(crate) const OWL: &str = "http://www.w3.org/2002/07/owl#";
pub(crate) const EX: &str = "http://ex.org/";

thread_local! {
    /// The memory bound of the deletions this thread starts, in place of the closure's.
    pub(crate) static HELD_BOUND: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// A removal whose search holds more than the deletion's memory bound stops the
/// operator's pass with the bound's [`Fallback`], which a run answers with a full
/// run, and the pass releases what it reserved.
#[test]
fn the_memory_bound_stops_a_pass_of_the_operator() {
    let v = Vocab::new();
    let id = |s: &str| v.iri[s];
    let (sub, ty) = (id(&format!("{RDFS}subClassOf")), id(&format!("{RDF}type")));
    let class = |i: usize| id(&format!("{EX}C{i}"));
    let ind = |i: usize| id(&format!("{EX}i{i}"));
    let mut base: FxHashSet<Triple> = FxHashSet::default();
    for i in 0..5 {
        base.insert([class(i), sub, class(i + 1)]);
    }
    for i in 0..8 {
        base.insert([ind(i), ty, class(0)]);
    }
    let text = crate::RDFS_RULES;
    for (bound, fails) in [(None, false), (Some(0), true)] {
        let mut c = full(&v, text, &base);
        let mut now = base.clone();
        let removed = vec![[ind(0), ty, class(0)]];
        now.remove(&removed[0]);
        let snap = set_default_graph(&v, &now);
        let moved = c.terms.rebase(snap.clone()).unwrap();
        c.remap(&moved).unwrap();
        if let Some(mut l) = c.set_inputs(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap() {
            l.update(&[], &removed, crate::facts::rank);
            c.put_lookups(l);
        }
        let rules = compiled(text, &c.terms);
        let lim = limits();
        let used = lim.budget.used();
        HELD_BOUND.with(|b| b.set(bound));
        let r = update(&mut c, &rules, &lim, &[], &removed, None);
        HELD_BOUND.with(|b| b.set(None));
        match r {
            Err(e) => {
                assert!(fails, "{e:#}");
                let f = e.downcast_ref::<Fallback>().expect("a fallback");
                assert!(f.to_string().contains("held more than 0 bytes"), "{f}");
                // the pass's reservations are back, beside what the closure grew by
                drop(c);
                assert!(lim.budget.used() <= used, "{} > {used}", lim.budget.used());
            }
            Ok(up) => {
                assert!(!fails, "the deletion stayed within no memory");
                assert!(up.deleted.contains(&removed[0]), "{:?}", up.deleted);
                assert_eq!(render(&c), render(&full(&v, text, &now)));
            }
        }
    }
}

/// Directed closure reachability and shared-tail changed-list
/// preparation both respect the deletion memory bound and release all charges on
/// fallback.
#[test]
fn directed_closure_and_changed_lists_respect_memory_bound() {
    let v = Vocab::new();
    let id = |s: &str| v.iri[s];
    let sub = id(&format!("{RDFS}subClassOf"));
    let mut base: FxHashSet<Triple> = FxHashSet::default();
    for i in 0..5 {
        base.insert([v.classes[i], sub, v.classes[i + 1]]);
    }
    let text = crate::RDFS_RULES;
    let mut c = full(&v, text, &base);
    let mut now = base.clone();
    let removed = vec![[v.classes[2], sub, v.classes[3]]];
    now.remove(&removed[0]);
    let snap = set_default_graph(&v, &now);
    let moved = c.terms.rebase(snap.clone()).unwrap();
    c.remap(&moved).unwrap();
    if let Some(mut l) = c.set_inputs(snap, &[Id::DEFAULT_GRAPH]).unwrap() {
        l.update(&[], &removed, crate::facts::rank);
        c.put_lookups(l);
    }
    let rules = compiled(text, &c.terms);
    let lim = limits();
    let used = lim.budget.used();
    HELD_BOUND.with(|b| b.set(Some(0)));
    let r = update(&mut c, &rules, &lim, &[], &removed, None);
    HELD_BOUND.with(|b| b.set(None));
    let e = r.expect_err("directed closure build must respect held bound");
    assert!(e.downcast_ref::<Fallback>().is_some(), "{e:#}");
    drop(c);
    assert!(lim.budget.used() <= used, "{} > {used}", lim.budget.used());

    // Shared-tail explicit list preparation under HELD_BOUND = 0
    let first = id(&format!("{RDF}first"));
    let rest = id(&format!("{RDF}rest"));
    let nil = id(&format!("{RDF}nil"));
    let items = v.props[0];
    let mut lbase: FxHashSet<Triple> = FxHashSet::default();
    lbase.insert([v.inds[0], items, v.list_nodes[0]]);
    for i in 0..3 {
        lbase.insert([v.list_nodes[i], first, v.classes[i]]);
        lbase.insert([
            v.list_nodes[i],
            rest,
            if i + 1 < 3 { v.list_nodes[i + 1] } else { nil },
        ]);
    }
    let ltext = "@prefix ex: <http://ex.org/>.\n\
                     [m: (?c ex:p0 ?l), listMember(?l, ?x) -> (?c ex:p1 ?x)]";
    let mut lc = full(&v, ltext, &lbase);
    let mut lnow = lbase.clone();
    let lrem = vec![[v.list_nodes[2], first, v.classes[2]]];
    let lins = vec![[v.list_nodes[2], first, v.classes[5]]];
    lnow.remove(&lrem[0]);
    lnow.insert(lins[0]);
    let lsnap = set_default_graph(&v, &lnow);
    let lmoved = lc.terms.rebase(lsnap.clone()).unwrap();
    lc.remap(&lmoved).unwrap();
    if let Some(mut l) = lc.set_inputs(lsnap, &[Id::DEFAULT_GRAPH]).unwrap() {
        l.update(&lins, &lrem, crate::facts::rank);
        lc.put_lookups(l);
    }
    let lrules = compiled(ltext, &lc.terms);
    let llim = limits();
    let lused = llim.budget.used();
    HELD_BOUND.with(|b| b.set(Some(0)));
    let lr = update(&mut lc, &lrules, &llim, &lins, &lrem, None);
    HELD_BOUND.with(|b| b.set(None));
    let le = lr.expect_err("changed_lists preparation must respect held bound");
    assert!(le.downcast_ref::<Fallback>().is_some(), "{le:#}");
    drop(lc);
    assert!(
        llim.budget.used() <= lused,
        "{} > {lused}",
        llim.budget.used()
    );
}

/// `estimate_deletion_visits` only indexes constant keys appearing in compiled rules
/// and admits its projection tables against `limits.budget` before growth.
#[test]
fn estimate_deletion_visits_charges_and_ignores_unmatched_removed_objects() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let terms = Terms::new(snap);
    let text = "@prefix ex: <http://ex.org/>.\n\
                    [r: (?s ex:p ex:c) -> (?s ex:q ex:ok)]";
    let rules = compiled(text, &terms);
    let p = terms
        .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/p",
        )))
        .unwrap();
    let mut g = Graph::default();
    // Seed one fact so total_facts > 0.
    g.try_add_batch(vec![[10_000, p, 20_000]]).unwrap();
    let mut c = Closure::new(g, terms).unwrap();
    let plans = Plans::new(&mut c.graph, &rules).unwrap();

    // 5,000 removed `ex:p` triples with distinct non-matching objects.
    let removed: Vec<Triple> = (0..5_000u64)
        .map(|i| [100_000 + i, p, 200_000 + i])
        .collect();

    // A tight 8 KiB budget fits the single compiled `(ex:p, ex:c)` key in `by_po`
    // (whereas indexing all 5,000 removed `(p, o)` pairs would need >120 KiB).
    let tight = Limits {
        budget: Budget::new(Some(8 * 1024)),
        ..limits()
    };
    let est = estimate_deletion_visits(&c, &rules, &plans, &removed, &tight)
        .expect("unmatched removed objects must not grow projection tables");
    assert_eq!(est, 0);
    assert_eq!(tight.budget.used(), 0);
    assert!(tight.budget.peak() > 0 && tight.budget.peak() <= 8 * 1024);

    // A 1-byte budget must refuse before allocating the compiled pattern table.
    let tiny = Limits {
        budget: Budget::new(Some(1)),
        ..limits()
    };
    let err = estimate_deletion_visits(&c, &rules, &plans, &removed, &tiny)
        .expect_err("1-byte budget must reject estimator table allocation");
    assert!(
        crate::budget::BudgetFailure::from_anyhow(&err).is_some(),
        "{err:#}"
    );
    assert_eq!(tiny.budget.used(), 0);
}

/// With a nonzero memory allowance, operator neighbourhood scans count
/// rejected unflagged derived rows against `Bound` and poll cancellation.
#[test]
fn operator_candidate_scans_respect_visit_bound_and_cancel() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let terms = Terms::new(snap);
    let iri = |u: &str| {
        terms
            .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(u)))
            .unwrap()
    };
    let eq_p = iri(&format!("{OWL}sameAs"));
    let sub_p = iri(&format!("{RDFS}subClassOf"));
    let rdf_type = iri(&format!("{RDF}type"));
    let owl_transitive = iri(&format!("{OWL}TransitiveProperty"));
    let owl_symmetric = iri(&format!("{OWL}SymmetricProperty"));
    let sym_tr_p = 50_000u64;
    let rules_text = "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#>.\n\
                          @prefix owl: <http://www.w3.org/2002/07/owl#>.\n\
                          @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>.\n\
                          [eq-sym: (?x owl:sameAs ?y) -> (?y owl:sameAs ?x)]\n\
                          [eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z) -> (?x owl:sameAs ?z)]\n\
                          [sub: (?x rdfs:subClassOf ?y), (?y rdfs:subClassOf ?z) -> (?x rdfs:subClassOf ?z)]\n\
                          [trp: (?p rdf:type owl:TransitiveProperty), (?x ?p ?y), (?y ?p ?z) -> (?x ?p ?z)]\n\
                          [symp: (?p rdf:type owl:SymmetricProperty), (?x ?p ?y), notLiteral(?y) -> (?y ?p ?x)]";
    let rules = compiled(rules_text, &terms);

    // Build a derived tier with 2,500 unflagged derived rows per predicate and only 1
    // flagged explicit edge, so scanning only flagged matches would visit 1 row while
    // scanning all candidates visits > 2,500 rows.
    let mut g = Graph::default();
    let mut rows: Vec<Triple> = Vec::new();
    rows.push([sym_tr_p, rdf_type, owl_transitive]);
    rows.push([sym_tr_p, rdf_type, owl_symmetric]);
    let guard_end = rows.len() as u32;
    for &p in &[eq_p, sub_p, sym_tr_p] {
        rows.push([100_001, p, 100_002]);
        for i in 0..2_500u64 {
            rows.push([200_000, p, 300_000 + i]);
        }
    }
    g.try_add_batch(rows).unwrap();
    for r in 0..guard_end {
        g.set_flag_with(r, true, false).unwrap();
    }
    // Flag only the single explicit edge for each predicate.
    for idx in 0..3u32 {
        g.set_flag_with(guard_end + idx * 2_501, true, false)
            .unwrap();
    }

    let budget = Budget::new(Some(64 << 20));
    let mut noop_visit = |_: u64| Ok(());
    // 0. `DeletionOps::detect` itself meters `pred_has_ambiguous_literals`,
    //    `pred_has_literal_subject`, and `guarded_has_literal_subject` against `Bound`
    //    and polls cancellation mid-scan.
    let irref_rules_text = "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#>.\n\
                                @prefix owl: <http://www.w3.org/2002/07/owl#>.\n\
                                @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>.\n\
                                [sub-irref: (?x rdfs:subClassOf ?y), (?y rdfs:subClassOf ?z), notEqual(?x, ?z) -> (?x rdfs:subClassOf ?z)]";
    let irref_guarded_text = "@prefix owl: <http://www.w3.org/2002/07/owl#>.\n\
                                  @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>.\n\
                                  [trp-irref: (?p rdf:type owl:TransitiveProperty), (?x ?p ?y), (?y ?p ?z), notEqual(?x, ?z) -> (?x ?p ?z)]";
    let irref_rules = compiled(irref_rules_text, &terms);
    let irref_guarded_rules = compiled(irref_guarded_text, &terms);
    for (label, det_rules) in [
        ("detect equivalence ambiguity", &rules),
        ("detect fixed irreflexive literal subject", &irref_rules),
        (
            "detect guarded irreflexive literal subject",
            &irref_guarded_rules,
        ),
    ] {
        let bound = Bound::new(&budget, 1_500, 64 << 20);
        let mut visit = |n: u64| bound.add(n).map_err(anyhow::Error::from);
        let err = match crate::closure::DeletionOps::detect(
            det_rules, &g, &terms, &budget, None, &mut visit,
        ) {
            Ok(_) => panic!("{label}: detection scan must hit visit bound"),
            Err(e) => e,
        };
        assert!(
            err.downcast_ref::<Fallback>()
                .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
            "{label}: unexpected error: {err:#}"
        );
        assert!(bound.visits() > 1_500, "{label}: {}", bound.visits());

        let cancel = AtomicBool::new(false);
        let seen_batch = AtomicBool::new(false);
        let mut total_visits = 0u64;
        let mut visit_c = |n: u64| {
            total_visits += n;
            if n >= 1_024 {
                seen_batch.store(true, Ordering::Relaxed);
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        };
        let cerr = match crate::closure::DeletionOps::detect(
            det_rules,
            &g,
            &terms,
            &budget,
            Some(&cancel),
            &mut visit_c,
        ) {
            Ok(_) => panic!("{label}: cancellation must stop detection scan"),
            Err(e) => e,
        };
        assert!(
            seen_batch.load(Ordering::Relaxed),
            "{label}: must trigger on a full detection scan batch"
        );
        assert!(
            (1_024..2_500).contains(&total_visits),
            "{label}: expected mid-scan stop in [1024, 2500), got {total_visits}"
        );
        assert!(
            cerr.to_string().contains("cancelled"),
            "{label}: unexpected cancel error: {cerr:#}"
        );
    }

    // Dedicated guarded-declaration fixture with 2,500 `rdf:type owl:TransitiveProperty`
    // declarations so the guard scan loop itself is exercised for both visit-bound
    // fallback and mid-loop cancellation (not just the nested per-predicate scan).
    {
        let mut g_guards = Graph::default();
        let guard_rows: Vec<Triple> = (0..2_500u64)
            .map(|i| [600_000 + i, rdf_type, owl_transitive])
            .collect();
        g_guards.try_add_batch(guard_rows).unwrap();
        let bound = Bound::new(&budget, 1_500, 64 << 20);
        let mut visit = |n: u64| bound.add(n).map_err(anyhow::Error::from);
        let err = match crate::closure::DeletionOps::detect(
            &irref_guarded_rules,
            &g_guards,
            &terms,
            &budget,
            None,
            &mut visit,
        ) {
            Ok(_) => panic!("guard scan loop must hit visit bound"),
            Err(e) => e,
        };
        assert!(
            err.downcast_ref::<Fallback>()
                .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
            "guard scan loop: unexpected error: {err:#}"
        );
        assert!(bound.visits() > 1_500 && bound.visits() < 2_500);

        let cancel = AtomicBool::new(false);
        let seen_batch = AtomicBool::new(false);
        let mut total_visits = 0u64;
        let mut visit_c = |n: u64| {
            total_visits += n;
            if n >= 1_024 {
                seen_batch.store(true, Ordering::Relaxed);
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        };
        let cerr = match crate::closure::DeletionOps::detect(
            &irref_guarded_rules,
            &g_guards,
            &terms,
            &budget,
            Some(&cancel),
            &mut visit_c,
        ) {
            Ok(_) => panic!("guard scan loop must cancel mid-scan"),
            Err(e) => e,
        };
        assert!(seen_batch.load(Ordering::Relaxed));
        assert!(
            (1_024..2_500).contains(&total_visits),
            "guard scan loop: expected mid-scan stop in [1024, 2500), got {total_visits}"
        );
        assert!(cerr.to_string().contains("cancelled"), "{cerr:#}");
    }

    for (label, pred) in [
        ("undirected equivalence", eq_p),
        ("directed transitive", sub_p),
        ("guarded symmetric traversal", sym_tr_p),
    ] {
        // 1. Tight visit bound with generous nonzero memory allowance triggers Fallback.
        let mut ops =
            crate::closure::DeletionOps::detect(&rules, &g, &terms, &budget, None, &mut noop_visit)
                .unwrap()
                .expect("closure ops");
        let bound = Bound::new(&budget, 1_500, 64 << 20);
        let mut visit = |n: u64| bound.add(n).map_err(anyhow::Error::from);
        ops.ensure_pred(pred, &g, &budget, None, &mut visit)
            .unwrap();
        let mut scratch = ReachScratch::new(&budget);
        // The unconnected fan-out must cost nothing for this short proof.
        assert!(
            ops.proved_by_base(
                &[100_001, pred, 100_002],
                &g,
                &terms,
                &mut scratch,
                None,
                &mut visit
            )
            .unwrap()
        );
        assert!(bound.visits() < 10);
        let err = ops
            .proved_by_base(
                &[200_000, pred, 999_999],
                &g,
                &terms,
                &mut scratch,
                None,
                &mut visit,
            )
            .expect_err(&format!(
                "{label}: large unflagged scan must hit visit bound"
            ));
        assert!(
            err.downcast_ref::<Fallback>()
                .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
            "{label}: unexpected error: {err:#}"
        );
        assert!(
            bound.visits() > 1_500,
            "{label}: expected >1500 visits, got {}",
            bound.visits()
        );

        // 2. Cancellation during candidate scan with nonzero memory allowance stops cleanly.
        let mut ops_c =
            crate::closure::DeletionOps::detect(&rules, &g, &terms, &budget, None, &mut noop_visit)
                .unwrap()
                .expect("closure ops");
        let cancel = AtomicBool::new(false);
        let seen_batch = AtomicBool::new(false);
        let mut total_visits = 0u64;
        let mut visit_c = |n: u64| {
            total_visits += n;
            if n >= 1_024 {
                seen_batch.store(true, Ordering::Relaxed);
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        };
        ops_c
            .ensure_pred(pred, &g, &budget, None, &mut noop_visit)
            .unwrap();
        let cerr = ops_c
            .proved_by_base(
                &[200_000, pred, 999_999],
                &g,
                &terms,
                &mut scratch,
                Some(&cancel),
                &mut visit_c,
            )
            .expect_err(&format!("{label}: cancellation must stop candidate scan"));
        assert!(
            seen_batch.load(Ordering::Relaxed),
            "{label}: must trigger on a full candidate scan batch"
        );
        assert!(
            (1_024..2_500).contains(&total_visits),
            "{label}: expected mid-scan stop in [1024, 2500), got {total_visits}"
        );
        assert!(
            cerr.to_string().contains("cancelled"),
            "{label}: unexpected cancel error: {cerr:#}"
        );
    }
}

/// Base-tier scans with few or no accepted facts and a large rejected range in an
/// unselected graph (or across multi-graph passes) meter raw rows before filtering and
/// stop on both `Bound` and mid-scan cancellation in detection, reachability building,
/// and ordered list lookups.
#[test]
fn metered_base_scans_count_rejected_rows_in_detection_reachability_and_lists() {
    let store = Store::in_memory(StoreOptions::default());
    let unselected = "http://ex.org/unselected";
    let input_g1 = "http://ex.org/g1";
    let input_g2 = "http://ex.org/g2";
    let same_as = format!("{OWL}sameAs");
    let sub_class = format!("{RDFS}subClassOf");
    let rdf_first = format!("{RDF}first");
    let rdf_rest = format!("{RDF}rest");
    let rdf_nil = format!("{RDF}nil");
    let cell = "http://ex.org/cell";

    let mut nq = String::new();
    // 2,500 rejected rows in `unselected` for each scanned pattern, and 0 accepted rows
    // in `input_g1` for `owl:sameAs` / `rdfs:subClassOf`.
    for i in 0..2_500usize {
        let s = format!("http://ex.org/s{i}");
        let o = format!("http://ex.org/o{i}");
        nq.push_str(&format!("<{s}> <{same_as}> <{o}> <{unselected}> .\n"));
        nq.push_str(&format!("<{cell}> <{sub_class}> <{o}> <{unselected}> .\n"));
        nq.push_str(&format!("<{cell}> <{rdf_first}> <{o}> <{unselected}> .\n"));
        nq.push_str(&format!("<{s}> <{rdf_rest}> <{cell}> <{unselected}> .\n"));
    }
    // Seed `input_g1` and `input_g2` so their graph ids exist in the snapshot.
    nq.push_str(&format!(
        "<http://ex.org/keep_s> <http://ex.org/other> <http://ex.org/keep_o> <{input_g1}> .\n"
    ));
    nq.push_str(&format!(
        "<http://ex.org/keep_s> <http://ex.org/other> <http://ex.org/keep_o> <{input_g2}> .\n"
    ));
    nq.push_str(&format!(
        "<{cell}> <{rdf_rest}> <{rdf_nil}> <{input_g1}> .\n"
    ));
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();

    let snap = store.snapshot();
    let terms = Terms::new(snap.clone());
    let id = |iri: &str| snap.lookup_iri(iri).unwrap().0;
    let g1_id = Id(id(input_g1));
    let g2_id = Id(id(input_g2));
    let sub_p = id(&sub_class);
    let cell_id = id(cell);
    let first_p = id(&rdf_first);

    let rules = compiled(
        "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#>.\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#>.\n\
             [eq-sym: (?x owl:sameAs ?y) -> (?y owl:sameAs ?x)]\n\
             [eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z) -> (?x owl:sameAs ?z)]\n\
             [sub: (?x rdfs:subClassOf ?y), (?y rdfs:subClassOf ?z) -> (?x rdfs:subClassOf ?z)]",
        &terms,
    );
    let budget = Budget::new(Some(64 << 20));
    let g_single = Graph::with_base(Arc::new(Base::new(snap.clone(), &[g1_id]).unwrap()));

    // 1. `DeletionOps::detect` scans rejected `owl:sameAs` base rows and hits Bound/cancel.
    let b_det = Bound::new(&budget, 1_500, 64 << 20);
    let mut v_det = |n: u64| b_det.add(n).map_err(anyhow::Error::from);
    let err = match crate::closure::DeletionOps::detect(
        &rules, &g_single, &terms, &budget, None, &mut v_det,
    ) {
        Ok(_) => panic!("detect over rejected base range must hit visit bound"),
        Err(e) => e,
    };
    assert!(
        err.downcast_ref::<Fallback>()
            .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
        "{err:#}"
    );
    assert!(b_det.visits() > 1_500);

    // Count visits across callbacks. The batch crossing 1,024 visits
    // can overshoot by at most 31 rows and must observe cancellation.
    let cancel_det = AtomicBool::new(false);
    let seen_det = AtomicBool::new(false);
    let mut total_det = 0u64;
    let mut vc_det = |n: u64| {
        total_det += n;
        if total_det >= 1_024 {
            seen_det.store(true, Ordering::Relaxed);
            cancel_det.store(true, Ordering::Relaxed);
        }
        Ok(())
    };
    let cerr = match crate::closure::DeletionOps::detect(
        &rules,
        &g_single,
        &terms,
        &budget,
        Some(&cancel_det),
        &mut vc_det,
    ) {
        Ok(_) => panic!("detect over rejected base range must cancel mid-scan"),
        Err(e) => e,
    };
    assert!(seen_det.load(Ordering::Relaxed));
    assert!(
        (1_024..1_056).contains(&total_det),
        "detect cancel must stop mid-scan, got {total_det}"
    );
    assert!(cerr.to_string().contains("cancelled"), "{cerr:#}");

    // 2. `DeletionOps::proved_by_base` on `rdfs:subClassOf` scans rejected base rows with 0
    //    accepted facts and hits Bound + mid-scan cancel.
    let sub_rules = compiled(
        "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#>.\n\
             [sub: (?x rdfs:subClassOf ?y), (?y rdfs:subClassOf ?z) -> (?x rdfs:subClassOf ?z)]",
        &terms,
    );
    let g_multi = Graph::with_base(Arc::new(Base::new(snap.clone(), &[g1_id, g2_id]).unwrap()));
    let mut noop = |_: u64| Ok(());
    let mut ops =
        crate::closure::DeletionOps::detect(&sub_rules, &g_multi, &terms, &budget, None, &mut noop)
            .unwrap()
            .expect("sub op");
    let b_reach = Bound::new(&budget, 1_500, 64 << 20);
    let mut v_reach = |n: u64| b_reach.add(n).map_err(anyhow::Error::from);
    ops.ensure_pred(sub_p, &g_multi, &budget, None, &mut noop)
        .unwrap();
    let mut scratch = ReachScratch::new(&budget);
    let err = ops
        .proved_by_base(
            &[cell_id, sub_p, cell_id],
            &g_multi,
            &terms,
            &mut scratch,
            None,
            &mut v_reach,
        )
        .expect_err("proof over rejected base range must hit visit bound");
    assert!(
        err.downcast_ref::<Fallback>()
            .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
        "{err:#}"
    );
    assert!(b_reach.visits() > 1_500);

    let cancel_r = AtomicBool::new(false);
    let seen_r = AtomicBool::new(false);
    let mut total_r = 0u64;
    let mut vc_r = |n: u64| {
        total_r += n;
        if total_r >= 1_024 {
            seen_r.store(true, Ordering::Relaxed);
            cancel_r.store(true, Ordering::Relaxed);
        }
        Ok(())
    };
    let cerr = ops
        .proved_by_base(
            &[cell_id, sub_p, cell_id],
            &g_multi,
            &terms,
            &mut scratch,
            Some(&cancel_r),
            &mut vc_r,
        )
        .expect_err("proof over rejected base range must cancel mid-scan");
    assert!(seen_r.load(Ordering::Relaxed));
    assert!(
        (1_024..1_056).contains(&total_r),
        "proof cancel must stop mid-scan, got {total_r}"
    );
    assert!(cerr.to_string().contains("cancelled"), "{cerr:#}");

    // 3. Multi-graph ordered list lookup (`changed_lists`) scans rejected base rows
    //    across passes and hits Bound + mid-scan cancel inside the base scan (not on
    //    the 1-row indexing flush).
    let c_multi = Closure::new(g_multi, Terms::new(snap)).unwrap();
    let lim = Limits {
        budget: Budget::new(Some(64 << 20)),
        ..limits()
    };
    let rem = vec![[cell_id, first_p, 999_999]];
    let b_list = Bound::new(&lim.budget, 1_500, 64 << 20);
    let Err(err) = changed_lists(&c_multi, &[], &rem, true, &lim, &b_list) else {
        panic!("multi-graph changed_lists over rejected base range must hit visit bound");
    };
    assert!(
        err.downcast_ref::<Fallback>()
            .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
        "{err:#}"
    );
    assert!(b_list.visits() > 1_500);

    let cancel_l = Arc::new(AtomicBool::new(false));
    let seen_l = AtomicBool::new(false);
    let mut total_l = 0u64;
    let lim_l = Limits {
        cancel: Some(cancel_l.clone()),
        budget: Budget::new(Some(64 << 20)),
        ..limits()
    };
    let mut vc_l = |n: u64| {
        total_l += n;
        if total_l >= 1_024 {
            seen_l.store(true, Ordering::Relaxed);
            cancel_l.store(true, Ordering::Relaxed);
        }
        Ok(())
    };
    let Err(cerr) = changed_lists_metered(&c_multi, &[], &rem, true, &lim_l, &mut vc_l) else {
        panic!("multi-graph changed_lists over rejected base range must cancel mid-scan");
    };
    assert!(seen_l.load(Ordering::Relaxed));
    assert!(
        (1_024..1_056).contains(&total_l),
        "list cancel must stop on the batch crossing 1,024 visits, got {total_l}"
    );
    assert!(cerr.to_string().contains("cancelled"), "{cerr:#}");
}

/// When a committed predicate range has all of its rows suppressed by deletions in the
/// snapshot's delta (so zero rows reach `Base::scan_impl`'s row callback), the snapshot
/// merge itself still meters deleted-key work and polls cancellation across detection,
/// reachability building, and multi-graph list tracking.
#[test]
fn metered_base_scans_count_delta_deleted_rows_in_detection_reachability_and_lists() {
    let store = Store::in_memory(StoreOptions::default());
    let unselected = "http://ex.org/unselected";
    let input_g1 = "http://ex.org/g1";
    let input_g2 = "http://ex.org/g2";
    let same_as = format!("{OWL}sameAs");
    let sub_class = format!("{RDFS}subClassOf");
    let rdf_first = format!("{RDF}first");
    let rdf_rest = format!("{RDF}rest");
    let rdf_nil = format!("{RDF}nil");
    let cell = "http://ex.org/cell";

    let mut nq = String::new();
    for i in 0..2_500usize {
        let s = format!("http://ex.org/ds{i}");
        let o = format!("http://ex.org/do{i}");
        nq.push_str(&format!("<{s}> <{same_as}> <{o}> <{unselected}> .\n"));
        nq.push_str(&format!("<{cell}> <{sub_class}> <{o}> <{unselected}> .\n"));
        nq.push_str(&format!("<{cell}> <{rdf_first}> <{o}> <{unselected}> .\n"));
        nq.push_str(&format!("<{s}> <{rdf_rest}> <{cell}> <{unselected}> .\n"));
    }
    nq.push_str(&format!(
        "<http://ex.org/keep_s> <http://ex.org/other> <http://ex.org/keep_o> <{input_g1}> .\n"
    ));
    nq.push_str(&format!(
        "<http://ex.org/keep_s> <http://ex.org/other> <http://ex.org/keep_o> <{input_g2}> .\n"
    ));
    nq.push_str(&format!(
        "<{cell}> <{rdf_rest}> <{rdf_nil}> <{input_g1}> .\n"
    ));
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    // Compact into committed base blocks, then delete every row in `unselected` via a
    // write transaction so `snap.delta.del` masks all 2,500 committed rows per pattern.
    store.compact().unwrap();
    let snap0 = store.snapshot();
    let id0 = |iri: &str| snap0.lookup_iri(iri).unwrap();
    let g_unsel = id0(unselected);
    let p_same = id0(&same_as);
    let p_sub = id0(&sub_class);
    let p_first = id0(&rdf_first);
    let p_rest = id0(&rdf_rest);
    let cell_id0 = id0(cell);
    let mut txn = store.write();
    for i in 0..2_500usize {
        let s = id0(&format!("http://ex.org/ds{i}"));
        let o = id0(&format!("http://ex.org/do{i}"));
        txn.delete([s, p_same, o, g_unsel]).unwrap();
        txn.delete([cell_id0, p_sub, o, g_unsel]).unwrap();
        txn.delete([cell_id0, p_first, o, g_unsel]).unwrap();
        txn.delete([s, p_rest, cell_id0, g_unsel]).unwrap();
    }
    txn.commit().unwrap();

    let snap = store.snapshot();
    let terms = Terms::new(snap.clone());
    let id = |iri: &str| snap.lookup_iri(iri).unwrap().0;
    let g1_id = Id(id(input_g1));
    let g2_id = Id(id(input_g2));
    let sub_p = id(&sub_class);
    let cell_id = id(cell);
    let first_p = id(&rdf_first);

    // Confirm zero visible rows exist for `owl:sameAs` and `rdfs:subClassOf` across the
    // entire snapshot (all 2,500 committed rows are suppressed in the merge).
    let mut visible = 0usize;
    snap.scan(sparkles_core::index::Perm::Pso, &[id(&same_as)], |c| {
        visible += match c {
            sparkles_core::store::Chunk::Block(_, s, e) => e - s,
            sparkles_core::store::Chunk::Row(_) => 1,
        };
        Ok(true)
    })
    .unwrap();
    assert_eq!(visible, 0);

    let rules = compiled(
        "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#>.\n\
             @prefix owl: <http://www.w3.org/2002/07/owl#>.\n\
             [eq-sym: (?x owl:sameAs ?y) -> (?y owl:sameAs ?x)]\n\
             [eq-trans: (?x owl:sameAs ?y), (?y owl:sameAs ?z) -> (?x owl:sameAs ?z)]\n\
             [sub: (?x rdfs:subClassOf ?y), (?y rdfs:subClassOf ?z) -> (?x rdfs:subClassOf ?z)]",
        &terms,
    );
    let budget = Budget::new(Some(64 << 20));
    let g_single = Graph::with_base(Arc::new(Base::new(snap.clone(), &[g1_id]).unwrap()));

    // 1. `DeletionOps::detect` over delta-deleted `owl:sameAs` range hits Bound & cancel.
    let b_det = Bound::new(&budget, 1_500, 64 << 20);
    let mut v_det = |n: u64| b_det.add(n).map_err(anyhow::Error::from);
    let err = match crate::closure::DeletionOps::detect(
        &rules, &g_single, &terms, &budget, None, &mut v_det,
    ) {
        Ok(_) => panic!("detect over delta-deleted range must hit visit bound"),
        Err(e) => e,
    };
    assert!(
        err.downcast_ref::<Fallback>()
            .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
        "{err:#}"
    );
    assert!(b_det.visits() > 1_500);

    // Count visits across callbacks. The batch crossing 1,024 visits
    // can overshoot by at most 31 rows and must observe cancellation.
    let cancel_det = AtomicBool::new(false);
    let seen_det = AtomicBool::new(false);
    let mut total_det = 0u64;
    let mut vc_det = |n: u64| {
        total_det += n;
        if total_det >= 1_024 {
            seen_det.store(true, Ordering::Relaxed);
            cancel_det.store(true, Ordering::Relaxed);
        }
        Ok(())
    };
    let cerr = match crate::closure::DeletionOps::detect(
        &rules,
        &g_single,
        &terms,
        &budget,
        Some(&cancel_det),
        &mut vc_det,
    ) {
        Ok(_) => panic!("detect over delta-deleted range must cancel mid-merge"),
        Err(e) => e,
    };
    assert!(seen_det.load(Ordering::Relaxed));
    assert!((1_024..1_056).contains(&total_det), "total_det={total_det}");
    assert!(cerr.to_string().contains("cancelled"), "{cerr:#}");

    // 2. `DeletionOps::proved_by_base` over delta-deleted `rdfs:subClassOf` range hits Bound & cancel.
    let sub_rules = compiled(
        "@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#>.\n\
             [sub: (?x rdfs:subClassOf ?y), (?y rdfs:subClassOf ?z) -> (?x rdfs:subClassOf ?z)]",
        &terms,
    );
    let g_multi = Graph::with_base(Arc::new(Base::new(snap.clone(), &[g1_id, g2_id]).unwrap()));
    let mut noop = |_: u64| Ok(());
    let mut ops =
        crate::closure::DeletionOps::detect(&sub_rules, &g_multi, &terms, &budget, None, &mut noop)
            .unwrap()
            .expect("sub op");
    let b_reach = Bound::new(&budget, 1_500, 64 << 20);
    let mut v_reach = |n: u64| b_reach.add(n).map_err(anyhow::Error::from);
    ops.ensure_pred(sub_p, &g_multi, &budget, None, &mut noop)
        .unwrap();
    let mut scratch = ReachScratch::new(&budget);
    let err = ops
        .proved_by_base(
            &[cell_id, sub_p, cell_id],
            &g_multi,
            &terms,
            &mut scratch,
            None,
            &mut v_reach,
        )
        .expect_err("proof over delta-deleted range must hit visit bound");
    assert!(
        err.downcast_ref::<Fallback>()
            .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
        "{err:#}"
    );
    assert!(b_reach.visits() > 1_500);

    let cancel_r = AtomicBool::new(false);
    let seen_r = AtomicBool::new(false);
    let mut total_r = 0u64;
    let mut vc_r = |n: u64| {
        total_r += n;
        if total_r >= 1_024 {
            seen_r.store(true, Ordering::Relaxed);
            cancel_r.store(true, Ordering::Relaxed);
        }
        Ok(())
    };
    let cerr = ops
        .proved_by_base(
            &[cell_id, sub_p, cell_id],
            &g_multi,
            &terms,
            &mut scratch,
            Some(&cancel_r),
            &mut vc_r,
        )
        .expect_err("proof over delta-deleted range must cancel mid-merge");
    assert!(seen_r.load(Ordering::Relaxed));
    assert!((1_024..1_056).contains(&total_r), "total_r={total_r}");
    assert!(cerr.to_string().contains("cancelled"), "{cerr:#}");

    // 3. Multi-graph `changed_lists` over delta-deleted `rdf:rest` range hits Bound & cancel.
    let c_multi = Closure::new(g_multi, Terms::new(snap)).unwrap();
    let lim = Limits {
        budget: Budget::new(Some(64 << 20)),
        ..limits()
    };
    let rem = vec![[cell_id, first_p, 999_999]];
    let b_list = Bound::new(&lim.budget, 1_500, 64 << 20);
    let Err(err) = changed_lists(&c_multi, &[], &rem, true, &lim, &b_list) else {
        panic!("multi-graph changed_lists over delta-deleted range must hit visit bound");
    };
    assert!(
        err.downcast_ref::<Fallback>()
            .is_some_and(|f| f.0.to_string().contains("visited more than 1500")),
        "{err:#}"
    );
    assert!(b_list.visits() > 1_500);

    let cancel_l = Arc::new(AtomicBool::new(false));
    let seen_l = AtomicBool::new(false);
    let mut total_l = 0u64;
    let lim_l = Limits {
        cancel: Some(cancel_l.clone()),
        budget: Budget::new(Some(64 << 20)),
        ..limits()
    };
    let mut vc_l = |n: u64| {
        total_l += n;
        if total_l >= 1_024 {
            seen_l.store(true, Ordering::Relaxed);
            cancel_l.store(true, Ordering::Relaxed);
        }
        Ok(())
    };
    let Err(cerr) = changed_lists_metered(&c_multi, &[], &rem, true, &lim_l, &mut vc_l) else {
        panic!("multi-graph changed_lists over delta-deleted range must cancel mid-merge");
    };
    assert!(seen_l.load(Ordering::Relaxed));
    assert!((1_024..1_056).contains(&total_l), "total_l={total_l}");
    assert!(cerr.to_string().contains("cancelled"), "{cerr:#}");
}

/// Shared-tail `changed_lists` with nonzero memory allowance scales linearly with
/// removed objects `M` independently of head count `N` even when all `M` `rdf:first`
/// values are removed from the tail (leaving unflagged rows in `c.graph` with no
/// replacement), and ticks visit-bound and mid-loop cancellation before `is_list` on
/// large mixed updates.
#[test]
fn shared_tail_changed_lists_scales_linearly_and_respects_bound_and_cancel() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let terms = Terms::new(snap.clone());
    let (first, rest, nil) = (terms.rdf_first, terms.rdf_rest, terms.rdf_nil);

    // Seed the `M` removed `rdf:first` rows on `tail` as unflagged derived candidates,
    // matching what `TierProgram::prepare` puts in `c.graph` before calling
    // `changed_lists`, with NO surviving `rdf:first` on `tail` (removal-only).
    let build_closure = |n_heads: u64, m_removed: u64| -> (Closure, u64, Vec<Triple>) {
        let tail = 900_000u64;
        let mut g = Graph::default();
        let mut rows: Vec<Triple> = Vec::new();
        rows.push([tail, rest, nil]);
        for i in 0..n_heads {
            let h = 100_000 + i;
            rows.push([h, first, 200_000 + i]);
            rows.push([h, rest, tail]);
        }
        let explicit_n = rows.len() as u32;
        let rem: Vec<Triple> = (0..m_removed).map(|j| [tail, first, 500_000 + j]).collect();
        rows.extend_from_slice(&rem);
        g.try_add_batch(rows).unwrap();
        for r in 0..explicit_n {
            g.set_flag_with(r, true, false).unwrap();
        }
        (
            Closure::new(g, Terms::new(snap.clone())).unwrap(),
            tail,
            rem,
        )
    };

    let n_heads = 40u64;
    let (c_small, _tail, rem_small) = build_closure(n_heads, 2);
    let lim = Limits {
        budget: Budget::new(Some(64 << 20)),
        ..limits()
    };
    let b_small = Bound::new(&lim.budget, u64::MAX, 64 << 20);
    let ch_small = changed_lists(&c_small, &[], &rem_small, false, &lim, &b_small).unwrap();
    assert_eq!(ch_small.heads.len(), (n_heads + 1) as usize);

    // Increase M from 2 to 1,500 while keeping N = 40 fixed and removing ALL `rdf:first`
    // values on `tail` (unflagged rows present in `c.graph`): visits must grow by
    // O(M) (not Θ(N * M) = 60,000).
    let (c_large, tail, rem_large) = build_closure(n_heads, 1_500);
    let b_large = Bound::new(&lim.budget, u64::MAX, 64 << 20);
    let ch_large = changed_lists(&c_large, &[], &rem_large, false, &lim, &b_large).unwrap();
    assert_eq!(ch_large.heads.len(), (n_heads + 1) as usize);
    let delta_visits = b_large.visits() - b_small.visits();
    assert!(
        (1_400..=5_000).contains(&delta_visits),
        "expected O(M) delta visits for removal-only shared tail, got {delta_visits} (small={}, large={})",
        b_small.visits(),
        b_large.visits()
    );

    // Also exercise the live `TierProgram::prepare` / `prove_batch` / `saturate` path
    // for removal-only and replacement shared-tail edits across explicit 1-thread and
    // multi-thread Rayon pools and multiple removal sizes, using per-graph atomic
    // probes to capture worker activity and verify exact triple-set equivalence with
    // full materialization.
    let live_derived_terms = |c: &Closure| -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> = (c.graph.offset()..c.graph.len())
            .filter(|&r| c.graph.alive(r))
            .map(|r| {
                let [s, p, o] = c.graph.triple(r);
                (
                    c.terms.term(s).unwrap().to_string(),
                    c.terms.term(p).unwrap().to_string(),
                    c.terms.term(o).unwrap().to_string(),
                )
            })
            .collect();
        out.sort_unstable();
        out
    };
    let full_derived_terms =
        |snap: &Arc<Snapshot>, rule_text: &str| -> Vec<(String, String, String)> {
            let tf = Terms::new(snap.clone());
            let rf = compiled(rule_text, &tf);
            let gf = Graph::with_base(Arc::new(
                Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap(),
            ));
            let mut cf = Closure::new(gf, tf).unwrap();
            engine::run(&mut cf.graph, &rf, &cf.terms, &limits(), None).unwrap();
            live_derived_terms(&cf)
        };

    let run_live_shared_tail = |threads: usize, m_removed: usize| {
        use crate::graph::ListProbePhase;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        pool.install(|| {
            let live_store = Store::in_memory(StoreOptions::default());
            let items = "http://ex.org/items";
            let out_p = "http://ex.org/hasMember";
            let rdf_first = format!("{RDF}first");
            let rdf_rest = format!("{RDF}rest");
            let rdf_nil = format!("{RDF}nil");
            let tail_iri = "http://ex.org/tail";
            let mut nq = format!("<{tail_iri}> <{rdf_rest}> <{rdf_nil}> .\n");
            for i in 0..20usize {
                nq.push_str(&format!(
                    "<http://ex.org/owner{i}> <{items}> <http://ex.org/head{i}> .\n"
                ));
                nq.push_str(&format!(
                    "<http://ex.org/head{i}> <{rdf_first}> <http://ex.org/val{i}> .\n"
                ));
                nq.push_str(&format!(
                    "<http://ex.org/head{i}> <{rdf_rest}> <{tail_iri}> .\n"
                ));
            }
            for j in 0..m_removed {
                nq.push_str(&format!(
                    "<{tail_iri}> <{rdf_first}> <http://ex.org/mv{j}> .\n"
                ));
            }
            live_store
                .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
                .unwrap();
            let snap0 = live_store.snapshot();
            let t0 = Terms::new(snap0.clone());
            let ltext = "@prefix ex: <http://ex.org/>.\n\
                             [m: (?c ex:items ?l), listMember(?l, ?x) -> (?c ex:hasMember ?x)]";
            let lrules0 = compiled(ltext, &t0);
            let g0 = Graph::with_base(Arc::new(
                Base::new(snap0.clone(), &[Id::DEFAULT_GRAPH]).unwrap(),
            ));
            let mut c0 = Closure::new(g0, t0).unwrap();
            engine::run(&mut c0.graph, &lrules0, &c0.terms, &limits(), None).unwrap();
            let tail_id = snap0.lookup_iri(tail_iri).unwrap().0;
            let first_id = snap0.lookup_iri(&rdf_first).unwrap().0;
            let rem_ids: Vec<Triple> = (0..m_removed)
                .map(|j| {
                    [
                        tail_id,
                        first_id,
                        snap0.lookup_iri(&format!("http://ex.org/mv{j}")).unwrap().0,
                    ]
                })
                .collect();
            let mut txn = live_store.write();
            for &[s, p, o] in &rem_ids {
                txn.delete([Id(s), Id(p), Id(o), Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            txn.commit().unwrap();
            let snap1 = live_store.snapshot();
            let moved = c0.terms.rebase(snap1.clone()).unwrap();
            c0.remap(&moved).unwrap();
            c0.set_inputs(snap1.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
            let lrules1 = compiled(ltext, &c0.terms);
            c0.graph.list_probe.reset();
            let up = update(&mut c0, &lrules1, &lim, &[], &rem_ids, None).unwrap();
            let proof_cands = c0.graph.list_probe.first_object_cands(ListProbePhase::Proof);
            let proof_walks = c0
                .graph
                .list_probe
                .explicit_list_walks(ListProbePhase::Proof);
            let proof_hits = c0
                .graph
                .list_probe
                .list_override_hits(ListProbePhase::Proof);
            let replay_cands = c0
                .graph
                .list_probe
                .first_object_cands(ListProbePhase::Replay);
            let replay_walks = c0
                .graph
                .list_probe
                .explicit_list_walks(ListProbePhase::Replay);
            let replay_hits = c0
                .graph
                .list_probe
                .list_override_hits(ListProbePhase::Replay);
            let rem_checks = c0.graph.list_probe.removed_list_checks();
            // Without per-cell caching, 20 heads * m_removed unflagged rows would add
            // Θ(N * M) visits; with caching, visits stay O(M).
            let visit_cap = (m_removed as u64) * 5 + 2_000;
            assert!(
                up.visited < visit_cap,
                "threads={threads} M={m_removed}: live removal-only shared tail rescanned unflagged rows: visits={} (cap={visit_cap})",
                up.visited
            );
            // Both backward proof (across all Rayon workers) and forward replay must
            // reuse `changed.new_members` with zero candidate scans or fallback walks.
            assert_eq!(
                proof_cands, 0,
                "threads={threads} M={m_removed}: backward proof rescanned dead tail rows: proof_cands={proof_cands}"
            );
            assert_eq!(
                proof_walks, 0,
                "threads={threads} M={m_removed}: backward proof fell back to list_explicit: proof_walks={proof_walks}"
            );
            assert!(
                proof_hits >= 40,
                "threads={threads} M={m_removed}: expected >= 40 override hits in backward proof, got {proof_hits}"
            );
            assert_eq!(
                replay_cands, 0,
                "threads={threads} M={m_removed}: live replay rescanned dead derived list rows: replay_cands={replay_cands}"
            );
            assert_eq!(
                replay_walks, 0,
                "threads={threads} M={m_removed}: live replay fell back to list_explicit: replay_walks={replay_walks}"
            );
            assert!(
                replay_hits >= 20,
                "threads={threads} M={m_removed}: expected >= 20 override hits in removal replay, got {replay_hits}"
            );
            // `consequences_batch` checks each dead list triple against the indexed
            // `removed_lists` set once instead of scanning `cx.removed` linearly.
            assert_eq!(
                rem_checks, m_removed as u64,
                "threads={threads} M={m_removed}: expected {m_removed} indexed removed-list checks, got {rem_checks}"
            );
            let got_removed = live_derived_terms(&c0);
            let expected_removed = full_derived_terms(&snap1, ltext);
            assert_eq!(got_removed, expected_removed);
            assert!(got_removed.is_empty());

            // Also verify live shared-tail replacement (non-empty `new_members`
            // override) proves cache reuse via override hits (not merely base-first
            // short-circuiting) and matches exact full-materialization triples.
            let rep_iri = "http://ex.org/replacement";
            let mut txn2 = live_store.write();
            let rep_id = txn2
                .intern(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                    rep_iri,
                )))
                .unwrap();
            let tail_id2 = snap1.lookup_iri(tail_iri).unwrap();
            let first_id2 = snap1.lookup_iri(&rdf_first).unwrap();
            txn2.insert([tail_id2, first_id2, rep_id, Id::DEFAULT_GRAPH])
                .unwrap();
            txn2.commit().unwrap();
            let snap2 = live_store.snapshot();
            let moved2 = c0.terms.rebase(snap2.clone()).unwrap();
            c0.remap(&moved2).unwrap();
            c0.set_inputs(snap2.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
            let lrules2 = compiled(ltext, &c0.terms);
            let ins_rep = [[
                snap2.lookup_iri(tail_iri).unwrap().0,
                snap2.lookup_iri(&rdf_first).unwrap().0,
                snap2.lookup_iri(rep_iri).unwrap().0,
            ]];
            c0.graph.list_probe.reset();
            let _up2 = update(&mut c0, &lrules2, &lim, &ins_rep, &[], None).unwrap();
            assert_eq!(
                c0.graph.list_probe.first_object_cands(ListProbePhase::Replay),
                0,
                "threads={threads} M={m_removed}: replacement replay scanned candidate rows"
            );
            assert_eq!(
                c0.graph.list_probe.explicit_list_walks(ListProbePhase::Replay),
                0,
                "threads={threads} M={m_removed}: replacement replay fell back to list_explicit"
            );
            assert!(
                c0.graph.list_probe.list_override_hits(ListProbePhase::Replay) >= 20,
                "threads={threads} M={m_removed}: replacement replay did not hit cached new_members override"
            );
            let got_replaced = live_derived_terms(&c0);
            let full_replaced = full_derived_terms(&snap2, ltext);
            assert_eq!(got_replaced, full_replaced);
            let mut expected_replaced: Vec<(String, String, String)> = Vec::with_capacity(40);
            for i in 0..20usize {
                expected_replaced.push((
                    format!("<http://ex.org/owner{i}>"),
                    format!("<{out_p}>"),
                    format!("<http://ex.org/val{i}>"),
                ));
                expected_replaced.push((
                    format!("<http://ex.org/owner{i}>"),
                    format!("<{out_p}>"),
                    format!("<{rep_iri}>"),
                ));
            }
            expected_replaced.sort_unstable();
            assert_eq!(got_replaced, expected_replaced);
        });
    };

    run_live_shared_tail(1, 400);
    run_live_shared_tail(4, 400);
    run_live_shared_tail(4, 1_500);

    // Broken shared tail with `changed.heads.is_empty()` (`old_m == None == new_m`):
    // an unrelated deletion triggers backward proof over the affected heads, which
    // must still reuse `changed.new_members` instead of rescanning the 400 removed
    // unflagged `rdf:first` rows on both 1-thread and 4-thread pools.
    for threads in [1usize, 4] {
        use crate::graph::ListProbePhase;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        pool.install(|| {
            let live_store = Store::in_memory(StoreOptions::default());
            let items = "http://ex.org/items";
            let alt_p = "http://ex.org/alt";
            let rdf_first = format!("{RDF}first");
            let rdf_rest = format!("{RDF}rest");
            let tail_iri = "http://ex.org/brokenTail";
            let mut nq = String::new();
            for i in 0..10usize {
                nq.push_str(&format!(
                    "<http://ex.org/owner{i}> <{items}> <http://ex.org/head{i}> .\n"
                ));
                nq.push_str(&format!(
                    "<http://ex.org/owner{i}> <{alt_p}> <http://ex.org/val{i}> .\n"
                ));
                nq.push_str(&format!(
                    "<http://ex.org/head{i}> <{rdf_first}> <http://ex.org/val{i}> .\n"
                ));
                nq.push_str(&format!(
                    "<http://ex.org/head{i}> <{rdf_rest}> <{tail_iri}> .\n"
                ));
            }
            for j in 0..400usize {
                nq.push_str(&format!(
                    "<{tail_iri}> <{rdf_first}> <http://ex.org/mv{j}> .\n"
                ));
            }
            live_store
                .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
                .unwrap();
            let snap0 = live_store.snapshot();
            let t0 = Terms::new(snap0.clone());
            let rtext = "@prefix ex: <http://ex.org/>.\n\
                             [m: (?c ex:items ?l), listMember(?l, ?x) -> (?c ex:hasMember ?x)]\n\
                             [a: (?c ex:alt ?x) -> (?c ex:hasMember ?x)]";
            let r0 = compiled(rtext, &t0);
            let g0 = Graph::with_base(Arc::new(
                Base::new(snap0.clone(), &[Id::DEFAULT_GRAPH]).unwrap(),
            ));
            let mut c0 = Closure::new(g0, t0).unwrap();
            engine::run(&mut c0.graph, &r0, &c0.terms, &limits(), None).unwrap();
            let tail_id = snap0.lookup_iri(tail_iri).unwrap().0;
            let first_id = snap0.lookup_iri(&rdf_first).unwrap().0;
            let alt_id = snap0.lookup_iri(alt_p).unwrap().0;
            let mut rem_ids: Vec<Triple> = (0..400usize)
                .map(|j| {
                    [
                        tail_id,
                        first_id,
                        snap0.lookup_iri(&format!("http://ex.org/mv{j}")).unwrap().0,
                    ]
                })
                .collect();
            for i in 0..10usize {
                rem_ids.push([
                    snap0
                        .lookup_iri(&format!("http://ex.org/owner{i}"))
                        .unwrap()
                        .0,
                    alt_id,
                    snap0
                        .lookup_iri(&format!("http://ex.org/val{i}"))
                        .unwrap()
                        .0,
                ]);
            }
            let mut txn = live_store.write();
            for &[s, p, o] in &rem_ids {
                txn.delete([Id(s), Id(p), Id(o), Id::DEFAULT_GRAPH])
                    .unwrap();
            }
            txn.commit().unwrap();
            let snap1 = live_store.snapshot();
            let moved = c0.terms.rebase(snap1.clone()).unwrap();
            c0.remap(&moved).unwrap();
            c0.set_inputs(snap1.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
            let r1 = compiled(rtext, &c0.terms);
            c0.graph.list_probe.reset();
            let _up = update(&mut c0, &r1, &lim, &[], &rem_ids, None).unwrap();
            assert_eq!(
                c0.graph
                    .list_probe
                    .first_object_cands(ListProbePhase::Proof),
                0,
                "threads={threads}: empty-heads backward proof rescanned dead tail rows"
            );
            assert_eq!(
                c0.graph
                    .list_probe
                    .explicit_list_walks(ListProbePhase::Proof),
                0,
                "threads={threads}: empty-heads backward proof fell back to list_explicit"
            );
            assert!(
                c0.graph
                    .list_probe
                    .list_override_hits(ListProbePhase::Proof)
                    >= 10,
                "threads={threads}: empty-heads backward proof missed new_members override"
            );
            assert_eq!(c0.graph.list_probe.removed_list_checks(), 400);
            assert_eq!(live_derived_terms(&c0), full_derived_terms(&snap1, rtext));
            assert!(live_derived_terms(&c0).is_empty());
        });
    }

    // Replay visibility guard (`replay_new_members_valid`) polls cancellation and
    // deadlines mid-scan across both store-backed (`Some(base)`) and in-memory
    // (`None`) fresh ranges, including bulk list inserts.
    {
        // (a) Store-backed non-list fresh range: cancel at row 500 stops at VISIT_BATCH.
        let vis_store = Store::in_memory(StoreOptions::default());
        let mut nq = String::new();
        let rdf_first = format!("{RDF}first");
        for j in 0..2_500usize {
            nq.push_str(&format!(
                "<http://ex.org/l{j}> <{rdf_first}> <http://ex.org/v{j}> .\n"
            ));
        }
        vis_store
            .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
            .unwrap();
        let vsnap = vis_store.snapshot();
        let vfirst = vsnap.lookup_iri(&rdf_first).unwrap().0;
        let mut vg_nonlist = Graph::with_base(Arc::new(
            Base::new(vsnap.clone(), &[Id::DEFAULT_GRAPH]).unwrap(),
        ));
        let start_nl = vg_nonlist.len();
        let nonlist_rows: Vec<Triple> = (0..2_500u64)
            .map(|j| [10_000 + j, 888_888, 20_000 + j])
            .collect();
        vg_nonlist.try_add_batch(nonlist_rows).unwrap();
        let end_nl = vg_nonlist.len();
        let vc_nl = Closure::new(vg_nonlist, Terms::new(vsnap.clone())).unwrap();

        let cancel_nl = Arc::new(AtomicBool::new(false));
        let lim_nl = Limits {
            cancel: Some(cancel_nl.clone()),
            budget: Budget::new(Some(64 << 20)),
            ..limits()
        };
        let mut seen_nl = 0usize;
        let err_nl = replay_new_members_valid_with(&vc_nl, start_nl, end_nl, &lim_nl, |_| {
            seen_nl += 1;
            if seen_nl == 500 {
                cancel_nl.store(true, Ordering::Relaxed);
            }
        })
        .expect_err("store-backed visibility guard must poll cancel mid-scan");
        assert!(err_nl.to_string().contains("cancelled"), "{err_nl:#}");
        assert_eq!(seen_nl, VISIT_BATCH as usize);

        // (b) Store-backed bulk list range: cancel at row 20 stops at BASE_PROBE_POLL (64).
        let mut vg_list = Graph::with_base(Arc::new(
            Base::new(vsnap.clone(), &[Id::DEFAULT_GRAPH]).unwrap(),
        ));
        let start_l = vg_list.len();
        let bulk_list_rows: Vec<Triple> = (0..2_500usize)
            .map(|j| {
                [
                    vsnap.lookup_iri(&format!("http://ex.org/l{j}")).unwrap().0,
                    vfirst,
                    vsnap.lookup_iri(&format!("http://ex.org/v{j}")).unwrap().0,
                ]
            })
            .collect();
        vg_list.try_add_batch(bulk_list_rows).unwrap();
        let end_l = vg_list.len();
        let vc_l = Closure::new(vg_list, Terms::new(vsnap.clone())).unwrap();

        let cancel_bl = Arc::new(AtomicBool::new(false));
        let lim_bl = Limits {
            cancel: Some(cancel_bl.clone()),
            budget: Budget::new(Some(64 << 20)),
            ..limits()
        };
        let mut seen_bl = 0usize;
        let err_bl = replay_new_members_valid_with(&vc_l, start_l, end_l, &lim_bl, |_| {
            seen_bl += 1;
            if seen_bl == 20 {
                cancel_bl.store(true, Ordering::Relaxed);
            }
        })
        .expect_err("bulk list visibility guard must poll cancel across base probes");
        assert!(err_bl.to_string().contains("cancelled"), "{err_bl:#}");
        assert_eq!(seen_bl, 64);

        // (c) In-memory (`None`) non-list fresh range: cancel at row 500 stops at VISIT_BATCH.
        let mut mg = Graph::default();
        let start_m = mg.len();
        let mem_rows: Vec<Triple> = (0..2_500u64)
            .map(|j| [10_000 + j, 888_888, 20_000 + j])
            .collect();
        mg.try_add_batch(mem_rows).unwrap();
        let end_m = mg.len();
        let mc = Closure::new(mg, Terms::new(vsnap.clone())).unwrap();

        let cancel_m = Arc::new(AtomicBool::new(false));
        let lim_m = Limits {
            cancel: Some(cancel_m.clone()),
            budget: Budget::new(Some(64 << 20)),
            ..limits()
        };
        let mut seen_m = 0usize;
        let err_m = replay_new_members_valid_with(&mc, start_m, end_m, &lim_m, |_| {
            seen_m += 1;
            if seen_m == 500 {
                cancel_m.store(true, Ordering::Relaxed);
            }
        })
        .expect_err("in-memory visibility guard must poll cancel mid-scan");
        assert!(err_m.to_string().contains("cancelled"), "{err_m:#}");
        assert_eq!(seen_m, VISIT_BATCH as usize);

        // (d) Expired deadline stops immediately at row 0 in both branches.
        let expired = Limits {
            deadline: Some(std::time::Instant::now() - std::time::Duration::from_secs(1)),
            budget: Budget::new(Some(64 << 20)),
            ..limits()
        };
        let mut seen_d1 = 0usize;
        let err_d1 = replay_new_members_valid_with(&vc_nl, start_nl, end_nl, &expired, |_| {
            seen_d1 += 1;
        })
        .expect_err("expired deadline must stop store-backed visibility guard");
        assert!(err_d1.to_string().contains("deadline"), "{err_d1:#}");
        assert_eq!(seen_d1, 0);

        let mut seen_d2 = 0usize;
        let err_d2 = replay_new_members_valid_with(&mc, start_m, end_m, &expired, |_| {
            seen_d2 += 1;
        })
        .expect_err("expired deadline must stop in-memory visibility guard");
        assert!(err_d2.to_string().contains("deadline"), "{err_d2:#}");
        assert_eq!(seen_d2, 0);
    }

    // Large mixed update with 2,500 ordinary non-list triples before 1 list triple
    // ticks visit-bound and mid-loop cancellation BEFORE `is_list`.
    let (c_bound, _, _) = build_closure(2, 0);
    let non_list_p = 777_777u64;
    let mut mixed_ins: Vec<Triple> = (0..2_500u64)
        .map(|j| [10_000 + j, non_list_p, 20_000 + j])
        .collect();
    mixed_ins.push([tail, first, 800_000]);
    let b_tight = Bound::new(&lim.budget, 1_200, 64 << 20);
    let Err(err) = changed_lists(&c_bound, &mixed_ins, &[], false, &lim, &b_tight) else {
        panic!("large non-list prefix in inserted must hit visit bound");
    };
    assert!(
        err.downcast_ref::<Fallback>()
            .is_some_and(|f| f.0.to_string().contains("visited more than 1200")),
        "unexpected error: {err:#}"
    );
    assert!(b_tight.visits() > 1_200 && b_tight.visits() < 2_500);

    // `any_checked` precheck polls cancellation mid-prefix over long non-list slices.
    {
        let cancel_pre = Arc::new(AtomicBool::new(false));
        let lim_pre = Limits {
            cancel: Some(cancel_pre.clone()),
            budget: Budget::new(Some(64 << 20)),
            ..limits()
        };
        let mut seen = 0usize;
        let err = any_checked(&mixed_ins, &lim_pre, |t| {
            seen += 1;
            if seen == 500 {
                cancel_pre.store(true, Ordering::Relaxed);
            }
            t[1] == first || t[1] == rest
        })
        .expect_err("any_checked must cancel mid-prefix");
        assert!(err.to_string().contains("cancelled"), "{err:#}");
        assert_eq!(seen, VISIT_BATCH as usize);
    }

    // Mid-loop cancellation: flag starts `false` and flips `true` on the first batch
    // during the non-list prefix in `removed`, proving cancellation is polled mid-loop.
    let cancel = Arc::new(AtomicBool::new(false));
    let seen_batch = AtomicBool::new(false);
    let mut total_c = 0u64;
    let lim_cancel = Limits {
        cancel: Some(cancel.clone()),
        budget: Budget::new(Some(64 << 20)),
        ..limits()
    };
    let mut visit_c = |n: u64| {
        total_c += n;
        if n >= 1_024 {
            seen_batch.store(true, Ordering::Relaxed);
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(())
    };
    let Err(cerr) =
        changed_lists_metered(&c_bound, &[], &mixed_ins, false, &lim_cancel, &mut visit_c)
    else {
        panic!("mid-loop cancellation must stop changed_lists");
    };
    assert!(
        seen_batch.load(Ordering::Relaxed),
        "cancellation must trigger mid-loop, not only at entry"
    );
    assert!((1_024..2_500).contains(&total_c), "total_c={total_c}");
    assert!(cerr.to_string().contains("cancelled"), "{cerr:#}");
}

/// Join-only deletions (no list edits and `closures: false`) anchor `Bound`'s memory
/// baseline after `Plans` and the first frontier/dedup set are held, matching the
/// documented contract: an update with ample hard budget and enough `HELD_BOUND` room
/// for proof scratch succeeds even when `Plans` alone exceeds `HELD_BOUND`.
#[test]
fn join_only_deletion_preserves_proof_phase_memory_baseline() {
    let store = Store::in_memory(StoreOptions::default());
    let p0_iri = format!("{EX}jp0");
    let q0_iri = format!("{EX}jq0");
    let nq = format!("<{EX}a0> <{p0_iri}> <{EX}b0> .\n<{EX}b0> <{q0_iri}> <{EX}c0> .\n");
    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    let snap0 = store.snapshot();
    let t0 = Terms::new(snap0.clone());
    // 300 join rules make `Plans` large (> 100 KiB), while deleting 1 fact needs only
    // a few KiB of proof scratch once `Plans` and the first frontier are held.
    let mut text = String::from("@prefix ex: <http://ex.org/>.\n");
    for i in 0..300usize {
        text.push_str(&format!(
            "[j{i}: (?x ex:jp{i} ?y), (?y ex:jq{i} ?z) -> (?x ex:jr{i} ?z)]\n"
        ));
    }
    let rules0 = compiled(&text, &t0);
    let mut probe_g = Graph::default();
    let plans_bytes = Plans::new(&mut probe_g, &rules0).unwrap().bytes;
    assert!(
        plans_bytes > 32_768,
        "fixture must produce substantial Plans allocation, got {plans_bytes}"
    );
    let scratch_cap = plans_bytes / 2;

    let rem_quad = [
        snap0.lookup_iri(&format!("{EX}a0")).unwrap(),
        snap0.lookup_iri(&p0_iri).unwrap(),
        snap0.lookup_iri(&format!("{EX}b0")).unwrap(),
        Id::DEFAULT_GRAPH,
    ];
    let mut txn = store.write();
    txn.delete(rem_quad).unwrap();
    txn.commit().unwrap();
    let snap1 = store.snapshot();

    let build_for_update = || {
        let g0 = Graph::with_base(Arc::new(
            Base::new(snap0.clone(), &[Id::DEFAULT_GRAPH]).unwrap(),
        ));
        let mut c = Closure::new(g0, Terms::new(snap0.clone())).unwrap();
        engine::run(&mut c.graph, &rules0, &c.terms, &limits(), None).unwrap();
        let moved = c.terms.rebase(snap1.clone()).unwrap();
        c.remap(&moved).unwrap();
        c.set_inputs(snap1.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
        let rules1 = compiled(&text, &c.terms);
        let rem = vec![[
            snap1.lookup_iri(&format!("{EX}a0")).unwrap().0,
            snap1.lookup_iri(&p0_iri).unwrap().0,
            snap1.lookup_iri(&format!("{EX}b0")).unwrap().0,
        ]];
        (c, rules1, rem)
    };

    // 1. With `closures: false`, ample hard budget (4 MiB -> 256-byte step granularity),
    //    and `HELD_BOUND = plans_bytes / 2` (strictly below `plans_bytes`, well above
    //    1-fact proof scratch), incremental deletion must succeed rather than falling
    //    back.
    let (mut c_ok, rules_ok, rem_ok) = build_for_update();
    let lim_ok = Limits {
        closures: false,
        budget: Budget::new(Some(4 << 20)),
        ..limits()
    };
    HELD_BOUND.with(|b| b.set(Some(scratch_cap)));
    let up = update(&mut c_ok, &rules_ok, &lim_ok, &[], &rem_ok, None)
        .expect("join-only deletion within proof-phase scratch cap must not fall back");
    HELD_BOUND.with(|b| b.set(None));
    assert!(
        up.held_beside <= scratch_cap,
        "held_beside={} exceeded scratch_cap={scratch_cap} (plans_bytes={plans_bytes})",
        up.held_beside
    );
    let r0_id = c_ok
        .terms
        .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            format!("{EX}jr0"),
        )))
        .unwrap();
    assert_eq!(
        c_ok.graph
            .cands(
                None,
                Some(r0_id),
                None,
                c_ok.graph.offset(),
                c_ok.graph.len()
            )
            .iter()
            .filter(|&r| c_ok.graph.alive(r))
            .count(),
        0
    );

    // 2. With `HELD_BOUND = Some(0)`, the proof-phase memory bound is still enforced
    //    and releases all reservations on fallback.
    let (mut c_zero, rules_zero, rem_zero) = build_for_update();
    let lim_zero = Limits {
        closures: false,
        budget: Budget::new(Some(4 << 20)),
        ..limits()
    };
    let used_before = lim_zero.budget.used();
    HELD_BOUND.with(|b| b.set(Some(0)));
    let err = update(&mut c_zero, &rules_zero, &lim_zero, &[], &rem_zero, None)
        .expect_err("HELD_BOUND = 0 must still stop proof-phase memory growth");
    HELD_BOUND.with(|b| b.set(None));
    assert!(
        err.downcast_ref::<Fallback>()
            .is_some_and(|f| f.0.to_string().contains("held more than 0 bytes")),
        "{err:#}"
    );
    drop(c_zero);
    assert!(
        lim_zero.budget.used() <= used_before,
        "{} > {used_before}",
        lim_zero.budget.used()
    );
}

/// `TierProgram::prepare` holds `plans_held` during `estimate_deletion_visits` so the
/// combined live memory of `Plans` and the estimator's projection maps + `>16`-variable
/// `var_bound` buffer cannot bypass a tight budget cap.
#[test]
fn deletion_memory_admission_charges_plans_during_estimate_and_var_bound_spill() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let terms = Terms::new(snap);
    // Rule with 20 variables (> 16) over only 2 predicates (`ex:p0`, `ex:out`) so
    // `by_p` stays in its initial 4-bucket table with no resize peak, isolating the
    // `var_bound` heap-spill charge directly.
    let text = "@prefix ex: <http://ex.org/>.\n\
                    [wide: (?v0 ex:p0 ?v1), (?v1 ex:p0 ?v2), (?v2 ex:p0 ?v3), (?v3 ex:p0 ?v4),\
                           (?v4 ex:p0 ?v5), (?v5 ex:p0 ?v6), (?v6 ex:p0 ?v7), (?v7 ex:p0 ?v8),\
                           (?v8 ex:p0 ?v9), (?v9 ex:p0 ?v10), (?v10 ex:p0 ?v11), (?v11 ex:p0 ?v12),\
                           (?v12 ex:p0 ?v13), (?v13 ex:p0 ?v14), (?v14 ex:p0 ?v15),\
                           (?v15 ex:p0 ?v16), (?v16 ex:p0 ?v17), (?v17 ex:p0 ?v18),\
                           (?v18 ex:p0 ?v19) -> (?v0 ex:out ?v19)]";
    let rules = compiled(text, &terms);
    assert!(rules[0].nvars > 16);
    let p0 = terms
        .id_for(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
            "http://ex.org/p0",
        )))
        .unwrap();
    let mut g = Graph::default();
    g.try_add_batch(vec![[10_000, p0, 20_000]]).unwrap();
    let mut c = Closure::new(g, terms).unwrap();
    let plans = Plans::new(&mut c.graph, &rules).unwrap();
    let removed = vec![[10_000, p0, 20_000]];

    // Measure exact un-stepped estimator peak alone (`limit < 16 KiB` keeps
    // `Budget::step == 0`, giving 1-byte granularity). Includes `by_p` (2 keys,
    // 4 buckets) + `var_bound` spill of `nvars` bytes.
    let probe_lim = Limits {
        budget: Budget::new(Some(16_000)),
        ..limits()
    };
    estimate_deletion_visits(&c, &rules, &plans, &removed, &probe_lim).unwrap();
    let est_peak = probe_lim.budget.peak();
    let by_p_bytes = table_bytes(table_capacity(2), size_of::<(u64, u64)>());
    assert_eq!(
        est_peak,
        by_p_bytes + rules[0].nvars,
        "estimator must charge exact by_p + >16-var SmallVec spill"
    );
    assert_eq!(probe_lim.budget.used(), 0);

    // Estimator alone fails when budget is 1 byte short of `est_peak`.
    let short_est = Limits {
        budget: Budget::new(Some(est_peak - 1)),
        ..limits()
    };
    let err = estimate_deletion_visits(&c, &rules, &plans, &removed, &short_est)
        .expect_err("1 byte short of estimator peak (including var_bound spill) must fail");
    assert!(
        crate::budget::BudgetFailure::from_anyhow(&err).is_some(),
        "{err:#}"
    );
    assert_eq!(short_est.budget.used(), 0);

    // Combined admission in `TierProgram::prepare`: pick a cap larger than `plans.bytes`
    // and larger than `est_peak` individually (plus the single removed triple), yet below
    // `plans.bytes + est_peak`. Because `plans_held` stays live during the estimate,
    // `prepare` must reject with `BudgetFailure` and release all charges.
    assert!(plans.bytes > 0);
    let combined_cap = (plans.bytes + est_peak) - 1;
    assert!(combined_cap > plans.bytes && combined_cap > est_peak);
    let lim_overlap = Limits {
        budget: Budget::new(Some(combined_cap)),
        ..limits()
    };
    let mut prog = TierProgram::default();
    let mut cx = TierCx {
        rules: &rules,
        limits: &lim_overlap,
        inserted: &[],
        removed: &removed,
        moved: &[],
        multi_graph: false,
        before_delete: None,
        rebuild: None,
        max_deletion_visits: None,
        max_deletion_held_bytes: None,
        out: Update::default(),
        started: std::time::Instant::now(),
    };
    let mut tstore = TierStore::new(&mut c, &lim_overlap.budget);
    let err = prog
        .prepare(&mut cx, &mut tstore)
        .expect_err("prepare must hold plans_held during estimate_deletion_visits");
    assert!(
        crate::budget::BudgetFailure::from_anyhow(&err).is_some(),
        "{err:#}"
    );
    assert_eq!(lim_overlap.budget.used(), 0);
}

/// The no-revival branch in `TierProgram::saturate` drops the backing allocation of
/// `overdeleted_touching_op` before releasing `overdeleted_held`.
#[test]
fn overdeleted_no_revival_drops_buffer_before_releasing_charge() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let terms = Terms::new(snap);
    let rules = compiled(crate::RDFS_RULES, &terms);
    let g = Graph::default();
    let mut c = Closure::new(g, terms).unwrap();
    let lim = Limits {
        budget: Budget::new(Some(64 << 20)),
        ..limits()
    };
    let mut prog = TierProgram::default();
    let mut held = Held::new(&lim.budget);
    for i in 0..256u64 {
        push_charged(&mut prog.overdeleted_touching_op, [i, 1, 2], &mut held).unwrap();
    }
    assert!(prog.overdeleted_touching_op.capacity() >= 256);
    assert!(held.bytes() >= 256 * size_of::<Triple>());
    prog.overdeleted_held = Some(held);
    let plans = Plans::new(&mut c.graph, &rules).unwrap();
    let plans_held = Held::try_new(&lim.budget, plans.bytes).unwrap();
    prog.del = Some(Deletion {
        bodies: BodyIndex::new(&rules, &plans, &lim).unwrap(),
        plans,
        _plans_held: plans_held,
        ops: None,
        bound: None,
        prep_visits: 0,
        prep_peak_held: 0,
        search: Search::new(&lim.budget),
        abort: AtomicBool::new(false),
    });
    let mut cx = TierCx {
        rules: &rules,
        limits: &lim,
        inserted: &[],
        removed: &[],
        moved: &[],
        multi_graph: false,
        before_delete: None,
        rebuild: None,
        max_deletion_visits: None,
        max_deletion_held_bytes: None,
        out: Update::default(),
        started: std::time::Instant::now(),
    };
    let mut tstore = TierStore::new(&mut c, &lim.budget);
    prog.saturate(&mut cx, &mut tstore).unwrap();
    assert_eq!(prog.overdeleted_touching_op.capacity(), 0);
    assert!(prog.overdeleted_held.is_none());
    assert_eq!(lim.budget.used(), 0);
}

#[test]
fn the_bound_counts_visits() {
    let budget = Budget::unlimited();
    let b = Bound::new(&budget, 10, usize::MAX);
    b.add(4).unwrap();
    b.add(6).unwrap();
    assert_eq!(b.visits(), 10);
    let f = b.add(1).unwrap_err();
    assert!(
        f.to_string()
            .contains("visited more than 10 rule instances"),
        "{f}"
    );
}

/// The consequences of a deleted fact stop at the bound also when their instances
/// come from a builtin that binds many values, `listMember` here: 2,000 members
/// twice give 4 million instances of one head.
#[test]
fn consequences_from_a_generator_stop_at_the_bound() {
    let mut ttl = String::from("<http://ex.org/a> <http://ex.org/p> (");
    for m in 0..2_000 {
        ttl.push_str(&format!(" <http://ex.org/m{m}>"));
    }
    ttl.push_str(" ) .\n");
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let terms = Terms::new(snap.clone());
    let text = "@prefix ex: <http://ex.org/>.
            [a: (?x ex:p ?l), listMember(?l, ?m), listMember(?l, ?n) -> (ex:s ex:r ex:o)]";
    let rules = compiled(text, &terms);
    let b = Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
    let mut g = Graph::with_base(Arc::new(b));
    // the fact the deletion removes, held in the derived tier as an update holds it
    let id = |l: &str| snap.lookup_iri(&format!("{EX}{l}")).unwrap().0;
    let l = snap
        .scan_keys(
            sparkles_core::index::Perm::Gspo,
            &[Id::DEFAULT_GRAPH.0, id("a"), id("p")],
        )
        .unwrap()[0][3];
    let dead = [id("a"), id("p"), l];
    g.try_add_batch(vec![dead]).unwrap();
    let mut c = Closure::new(g, terms).unwrap();
    let plans = Plans::new(&mut c.graph, &rules).unwrap();
    let lim = limits();
    let bound = Bound::new(&lim.budget, 2 * VISIT_BATCH, usize::MAX);
    let bodies = BodyIndex::new(&rules, &plans, &lim).unwrap();
    let e = consequences(&c, &rules, &plans, &bodies, &[dead], &lim, Some(&bound)).unwrap_err();
    assert!(e.is::<Fallback>(), "{e:#}");
    // a batch past the bound, and not the rest of the product
    assert!(
        bound.visits() <= 3 * VISIT_BATCH,
        "{} visits",
        bound.visits()
    );
}

#[test]
fn the_bound_counts_memory_from_its_start() {
    let budget = Budget::new(Some(1 << 20));
    // held before the deletion starts, which does not count
    let _before = Held::try_new(&budget, 1_000).unwrap();
    let b = Bound::new(&budget, u64::MAX, 500);
    let mut h = Held::try_new(&budget, 400).unwrap();
    b.add(1).unwrap();
    h.try_grow(200).unwrap();
    let f = b.add(1).unwrap_err();
    assert!(f.to_string().contains("held more than 500 bytes"), "{f}");
    assert!(b.peak_held() > 500, "{}", b.peak_held());
    h.shrink(600);
    b.add(1).unwrap();
}

/// xorshift64*
pub(crate) struct Rng(pub(crate) u64);
impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub(crate) fn pick<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len())]
    }
}

pub(crate) struct Vocab {
    /// the vocabulary in a named graph, and the explicit facts of a test in the
    /// default graph
    pub(crate) store: Store,
    pub(crate) snap: Arc<Snapshot>,
    pub(crate) classes: Vec<u64>,
    pub(crate) props: Vec<u64>,
    pub(crate) inds: Vec<u64>,
    pub(crate) lits: Vec<u64>,
    pub(crate) list_nodes: Vec<u64>,
    pub(crate) iri: FxHashMap<String, u64>,
}

impl Vocab {
    pub(crate) fn new() -> Vocab {
        let mut ttl = String::new();
        let mut names = Vec::new();
        for i in 0..6 {
            names.push(format!("{EX}C{i}"));
        }
        for i in 0..5 {
            names.push(format!("{EX}p{i}"));
        }
        for i in 0..8 {
            names.push(format!("{EX}i{i}"));
        }
        for i in 0..3 {
            names.push(format!("{EX}l{i}"));
        }
        for l in ["type", "first", "rest", "nil", "Property", "List"] {
            names.push(format!("{RDF}{l}"));
        }
        for l in [
            "subClassOf",
            "subPropertyOf",
            "domain",
            "range",
            "Class",
            "Resource",
            "Literal",
        ] {
            names.push(format!("{RDFS}{l}"));
        }
        for l in [
            "sameAs",
            "inverseOf",
            "TransitiveProperty",
            "SymmetricProperty",
            "FunctionalProperty",
            "InverseFunctionalProperty",
            "equivalentClass",
            "equivalentProperty",
            "intersectionOf",
            "unionOf",
            "hasValue",
            "onProperty",
            "someValuesFrom",
            "allValuesFrom",
            "Thing",
            "Class",
            "Restriction",
        ] {
            names.push(format!("{OWL}{l}"));
        }
        for n in &names {
            ttl.push_str(&format!("<urn:v> <urn:has> <{n}> <urn:vocab> .\n"));
        }
        for l in [
            "\"a\"",
            "\"b\"",
            "\"7\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        ] {
            ttl.push_str(&format!("<urn:v> <urn:has> {l} <urn:vocab> .\n"));
        }
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let iri: FxHashMap<String, u64> = names
            .iter()
            .map(|n| (n.clone(), snap.lookup_iri(n).unwrap().0))
            .collect();
        let get = |p: &str| -> Vec<u64> {
            let mut v: Vec<(String, u64)> = iri
                .iter()
                .filter(|(k, _)| k.starts_with(&format!("{EX}{p}")))
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            v.sort();
            v.into_iter().map(|x| x.1).collect()
        };
        let terms = Terms::new(snap.clone());
        let lits = ["\"a\"", "\"b\""]
            .iter()
            .map(|l| {
                terms
                    .id_for(&oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(
                        &l[1..2],
                    )))
                    .unwrap()
            })
            .chain([sparkles_core::id::Id::from_i64(7).unwrap().0])
            .collect();
        Vocab {
            store,
            classes: get("C"),
            props: get("p"),
            inds: get("i"),
            list_nodes: get("l"),
            lits,
            snap,
            iri,
        }
    }

    pub(crate) fn id(&self, ns: &str, l: &str) -> u64 {
        self.iri[&format!("{ns}{l}")]
    }

    /// A random triple: schema statements, typing, property assertions.
    pub(crate) fn triple(&self, r: &mut Rng, owl: bool) -> Triple {
        let rdf = |l| self.id(RDF, l);
        let rdfs = |l| self.id(RDFS, l);
        let o = |l| self.id(OWL, l);
        let (c, p, i) = (&self.classes, &self.props, &self.inds);
        let k = r.below(if owl { 20 } else { 10 });
        match k {
            0 => [r.pick(c), rdfs("subClassOf"), r.pick(c)],
            1 => [r.pick(p), rdfs("subPropertyOf"), r.pick(p)],
            2 => [r.pick(p), rdfs("domain"), r.pick(c)],
            3 => [r.pick(p), rdfs("range"), r.pick(c)],
            4 | 5 => [r.pick(i), rdf("type"), r.pick(c)],
            6..=8 => [r.pick(i), r.pick(p), r.pick(i)],
            9 => [r.pick(i), r.pick(p), r.pick(&self.lits)],
            10 => [r.pick(i), o("sameAs"), r.pick(i)],
            11 => [r.pick(p), o("inverseOf"), r.pick(p)],
            12 => [
                r.pick(p),
                rdf("type"),
                r.pick(&[
                    o("TransitiveProperty"),
                    o("SymmetricProperty"),
                    o("FunctionalProperty"),
                    o("InverseFunctionalProperty"),
                ]),
            ],
            13 => [r.pick(c), o("equivalentClass"), r.pick(c)],
            14 => [r.pick(c), o("hasValue"), r.pick(i)],
            15 => [r.pick(c), o("onProperty"), r.pick(p)],
            16 => [r.pick(c), o("someValuesFrom"), r.pick(c)],
            17 => [r.pick(c), o("allValuesFrom"), r.pick(c)],
            18 => [r.pick(p), o("equivalentProperty"), r.pick(p)],
            _ => [r.pick(c), rdf("type"), o("Class")],
        }
    }

    /// The triples of a two-member list for `owl:intersectionOf` or `owl:unionOf`.
    pub(crate) fn list(&self, r: &mut Rng) -> Vec<Triple> {
        let (first, rest, nil) = (
            self.id(RDF, "first"),
            self.id(RDF, "rest"),
            self.id(RDF, "nil"),
        );
        let (l0, l1) = (r.pick(&self.list_nodes), r.pick(&self.list_nodes));
        if l0 == l1 {
            return Vec::new();
        }
        let op = if r.below(2) == 0 {
            "intersectionOf"
        } else {
            "unionOf"
        };
        vec![
            [r.pick(&self.classes), self.id(OWL, op), l0],
            [l0, first, r.pick(&self.classes)],
            [l0, rest, l1],
            [l1, first, r.pick(&self.classes)],
            [l1, rest, nil],
        ]
    }
}

pub(crate) fn limits() -> Limits {
    Limits {
        max_iterations: 10_000,
        max_inferred: 10_000_000,
        budget: Budget::unlimited(),
        closures: false,
        magic: None,
        sampled_planning: false,
        relations: Default::default(),
        chase_mode: crate::ChaseMode::Restricted,
        cancel: None,
        deadline: None,
        progress: None,
    }
}

/// The rules of `text` as a run takes them: Jena rules, or the lowered program of the
/// built-in OWL rule set, whose chains and keys are relations (item 517).
pub(crate) fn compiled(text: &str, terms: &Terms) -> crate::RunRules {
    let rules = crate::parse_rules(text).unwrap();
    let mut w = crate::budget::WorkingWarnings::new(&terms.budget());
    let c = crate::RunRules::new(&rules, terms, &mut w).unwrap();
    assert!(
        c.iter()
            .all(|r| engine::incremental_blocker(r, terms).is_none())
    );
    c
}

/// Let `g` hold the relation facts of `rules`, hidden from every atom with a variable
/// predicate, when the rules have any, as a run of the built-in OWL rule set does.
pub(crate) fn with_relations(g: &mut Graph, rules: &[engine::CRule]) {
    if rules.iter().any(|r| {
        r.head.iter().any(|h| {
            matches!(h, engine::CHead::Triple(_, engine::Slot::Const(p), _)
                if crate::ir::lower::is_key(*p))
        })
    }) {
        g.set_relations();
    }
}

/// Make the default graph hold exactly `base`, and return its snapshot.
pub(crate) fn set_default_graph(v: &Vocab, base: &FxHashSet<Triple>) -> Arc<Snapshot> {
    let now = v.store.snapshot();
    let g = Id::DEFAULT_GRAPH;
    let mut txn = v.store.write();
    let have: Vec<[u64; 4]> = now
        .scan_keys(sparkles_core::index::Perm::Gspo, &[g.0])
        .unwrap()
        .iter()
        .map(|k| [k[1], k[2], k[3], k[0]])
        .collect();
    for q in &have {
        if !base.contains(&[q[0], q[1], q[2]]) {
            txn.delete([Id(q[0]), Id(q[1]), Id(q[2]), g]).unwrap();
        }
    }
    for t in base {
        assert!(
            t.iter()
                .all(|&x| Id(x).tag() != sparkles_core::id::Tag::Local)
        );
        txn.insert([Id(t[0]), Id(t[1]), Id(t[2]), g]).unwrap();
    }
    txn.commit().unwrap();
    let snap = v.store.snapshot();
    assert!(Arc::ptr_eq(&snap.generation, &v.snap.generation));
    snap
}

pub(crate) fn full(v: &Vocab, text: &str, base: &FxHashSet<Triple>) -> Closure {
    let snap = set_default_graph(v, base);
    let terms = Terms::new(snap.clone());
    let rules = compiled(text, &terms);
    let b = Base::new(snap, &[Id::DEFAULT_GRAPH]).unwrap();
    let mut g = Graph::with_base(Arc::new(b));
    with_relations(&mut g, &rules);
    engine::run(&mut g, &rules, &terms, &limits(), None).unwrap();
    Closure::new(g, terms).unwrap()
}

/// The facts of both tiers as text, explicit ones marked. A fact both tiers hold
/// appears twice when the derived tier does not flag it.
fn render(c: &Closure) -> std::collections::BTreeSet<String> {
    let s = |x: u64| c.terms.term(x).map_or(format!("?{x:x}"), |t| t.to_string());
    let line = |t: Triple, b: bool| {
        format!(
            "{} {} {}{}",
            s(t[0]),
            s(t[1]),
            s(t[2]),
            if b { " ." } else { "" }
        )
    };
    let mut out: std::collections::BTreeSet<String> = c.live().map(|(t, b)| line(t, b)).collect();
    c.graph
        .base()
        .unwrap()
        .for_each(None, None, None, |t| {
            out.insert(line(t, true));
            true
        })
        .unwrap();
    out
}

/// Check every lookup the closure remembers against a scan of the input graphs of
/// `snap`, and return the number of answers checked.
fn check_lookups(c: &Closure, snap: &Arc<Snapshot>, what: &str) -> usize {
    let Some(l) = c.lookups() else {
        return 0;
    };
    let plain = Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
    let answers = l.answers();
    for (k, facts, complete) in &answers {
        let at = |x: u64| (x != 0).then_some(x);
        let mut all = Vec::new();
        plain
            .for_each(at(k[0]), at(k[1]), at(k[2]), |t| {
                all.push(t);
                true
            })
            .unwrap();
        let ok = if *complete {
            *facts == all
        } else {
            all.starts_with(facts)
        };
        assert!(
            ok,
            "{what}: lookup {k:?} kept {facts:?} ({complete}), scan gives {all:?}"
        );
    }
    answers.len()
}

/// Random changes, each followed by an incremental run checked against a full run.
/// Some steps undo the previous one, and some reach their state through an earlier
/// commit, so the remembered lookups take in several commits at once.
/// The change an update reports against the closures around it: a derived fact
/// that was not in the old closure is an addition, a fact of the old closure that no
/// longer holds is a removal, an addition is a live derived fact, and a removed fact
/// either no longer holds or was derived again.
#[allow(clippy::too_many_arguments)]
fn check_change(
    c: &Closure,
    up: &Update,
    before: &FxHashSet<Triple>,
    base: &FxHashSet<Triple>,
    inserted: &[Triple],
    removed: &[Triple],
    what: &str,
) {
    let after: FxHashSet<Triple> = c.live().filter(|x| !x.1).map(|x| x.0).collect();
    let holds = |t: &Triple| after.contains(t) || base.contains(t);
    // the explicit facts before the update
    let old_base = |t: &Triple| (base.contains(t) && !inserted.contains(t)) || removed.contains(t);
    let added: FxHashSet<Triple> = up.added(c).collect();
    let deleted: FxHashSet<Triple> = up.deleted.iter().copied().collect();
    assert_eq!(deleted.len(), up.deleted.len(), "{what}: a removal twice");
    for t in after.difference(before) {
        if !old_base(t) {
            assert!(
                added.contains(t),
                "{what}: {t:?} appeared without an addition"
            );
        }
    }
    for t in before.iter().chain(removed) {
        if !holds(t) {
            assert!(deleted.contains(t), "{what}: {t:?} went without a removal");
        }
    }
    for t in &added {
        assert!(after.contains(t), "{what}: {t:?} added but not derived");
    }
    for t in &deleted {
        // a run's changes are net, and a fact this generator removes and inserts again
        // is reported removed while the base tier holds it again, as before the operator
        if inserted.contains(t) && removed.contains(t) {
            continue;
        }
        assert!(
            !holds(t) || added.contains(t),
            "{what}: {t:?} removed but still held (derived {}, explicit {}, inserted {}, \
                 removed {}, before {})",
            after.contains(t),
            base.contains(t),
            inserted.contains(t),
            removed.contains(t),
            before.contains(t)
        );
    }
}

fn differential(text: &str, owl: bool, lists: bool, seed: u64, steps: usize) -> (usize, usize) {
    let v = Vocab::new();
    let mut r = Rng(seed);
    let mut base: FxHashSet<Triple> = FxHashSet::default();
    for _ in 0..25 {
        base.insert(v.triple(&mut r, owl));
    }
    let mut c = full(&v, text, &base);
    let (mut incremental, mut fallbacks) = (0, 0);
    let mut checked = 0;
    let mut last: Option<(Vec<Triple>, Vec<Triple>)> = None;
    for step in 0..steps {
        let mut removed = Vec::new();
        let mut inserted = Vec::new();
        match last.take() {
            Some((ins, rem)) if r.below(4) == 0 => {
                // undo the previous step
                for t in ins {
                    if base.remove(&t) {
                        removed.push(t);
                    }
                }
                for t in rem {
                    if base.insert(t) {
                        inserted.push(t);
                    }
                }
            }
            _ => {
                let current: Vec<Triple> = {
                    let mut x: Vec<Triple> = base.iter().copied().collect();
                    x.sort_unstable();
                    x
                };
                for _ in 0..r.below(4) {
                    if !current.is_empty() {
                        let t = r.pick(&current);
                        if base.remove(&t) {
                            removed.push(t);
                        }
                    }
                }
                for _ in 0..r.below(5) {
                    let t = v.triple(&mut r, owl);
                    if base.insert(t) {
                        inserted.push(t);
                    }
                }
                if lists && r.below(6) == 0 {
                    for t in v.list(&mut r) {
                        if base.insert(t) {
                            inserted.push(t);
                        }
                    }
                }
            }
        }
        last = Some((inserted.clone(), removed.clone()));
        if r.below(3) == 0 {
            // an earlier commit with triples that the next one takes back
            let mut between = base.clone();
            for _ in 0..3 {
                between.insert(v.triple(&mut r, owl));
            }
            set_default_graph(&v, &between);
        }
        // the closure reads the input graphs of the new state, as an update does
        let snap = set_default_graph(&v, &base);
        let moved = c.terms.rebase(snap.clone()).unwrap();
        c.remap(&moved).unwrap();
        // the remembered lookups take the changes in, as `maintain::previous` does
        if let Some(mut l) = c.set_inputs(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap() {
            l.update(&inserted, &removed, crate::facts::rank);
            c.put_lookups(l);
        }
        let what = format!("seed {seed} step {step}");
        checked += check_lookups(&c, &snap, &what);
        let rules = compiled(text, &c.terms);
        let derived =
            |c: &Closure| -> FxHashSet<Triple> { c.live().filter(|x| !x.1).map(|x| x.0).collect() };
        let before = derived(&c);
        match update(&mut c, &rules, &limits(), &inserted, &removed, None) {
            Ok(up) => {
                incremental += 1;
                checked += check_lookups(&c, &snap, &what);
                check_change(&c, &up, &before, &base, &inserted, &removed, &what);
            }
            Err(e) => {
                assert!(e.downcast_ref::<Fallback>().is_some(), "{e:#}");
                fallbacks += 1;
                c = full(&v, text, &base);
                continue;
            }
        }
        let want = full(&v, text, &base);
        let (a, b) = (render(&c), render(&want));
        if a != b {
            let extra: Vec<_> = a.difference(&b).collect();
            let missing: Vec<_> = b.difference(&a).collect();
            panic!(
                "seed {seed} step {step}: removed {removed:?} inserted {inserted:?}\nextra {extra:#?}\nmissing {missing:#?}"
            );
        }
        c.compact_if_needed(false).unwrap();
    }
    assert!(checked > 0, "seed {seed}: no lookup was remembered");
    (incremental, fallbacks)
}

/// A scan that probes its candidates' heads in groups derives the same facts with
/// the same ids as the evaluation one candidate at a time, for random
/// OWL RL and RDFS programs, with and without a limit of inferred facts that stops a
/// run partway through a group.
#[test]
fn grouped_head_probes_match_one_at_a_time() {
    use std::sync::atomic::Ordering;
    let run = |text: &str, base: &FxHashSet<Triple>, v: &Vocab, cap: usize, off: bool| {
        let snap = set_default_graph(v, base);
        let terms = Terms::new(snap.clone());
        let rules = compiled(text, &terms);
        let b = Base::new(snap, &[Id::DEFAULT_GRAPH]).unwrap();
        let mut g = Graph::with_base(Arc::new(b));
        with_relations(&mut g, &rules);
        let mut lim = limits();
        lim.max_inferred = cap;
        engine::AHEAD_OFF.store(off, Ordering::Relaxed);
        let res = engine::run(&mut g, &rules, &terms, &lim, None);
        engine::AHEAD_OFF.store(false, Ordering::Relaxed);
        let facts: Vec<(Triple, bool)> = (g.offset()..g.len())
            .map(|i| (g.triple(i), g.alive(i)))
            .collect();
        (
            res.map(|o| o.iterations).map_err(|e| format!("{e:#}")),
            facts,
        )
    };
    let mut groups = 0;
    for (text, owl) in [(crate::OWL_RL_RULES, true), (crate::RDFS_RULES, false)] {
        for seed in 1..40u64 {
            let v = Vocab::new();
            let mut r = Rng(seed * 104_729 + 7);
            let mut base: FxHashSet<Triple> = FxHashSet::default();
            for _ in 0..60 {
                base.insert(v.triple(&mut r, owl));
            }
            for cap in [10_000_000, 1 + r.0 as usize % 200] {
                let before = engine::AHEAD_GROUPS.load(Ordering::Relaxed);
                let grouped = run(text, &base, &v, cap, false);
                groups += engine::AHEAD_GROUPS.load(Ordering::Relaxed) - before;
                let single = run(text, &base, &v, cap, true);
                assert_eq!(grouped, single, "seed {seed}, limit {cap}, owl {owl}");
            }
        }
    }
    assert!(groups > 1_000, "{groups}");
}

#[test]
fn rdfs_matches_full() {
    for seed in 1..25 {
        differential(crate::RDFS_RULES, false, false, seed, 25);
    }
}

#[test]
fn rdfs_simple_matches_full() {
    for seed in 1..25 {
        differential(crate::RDFS_SIMPLE_RULES, false, false, seed, 25);
    }
}

#[test]
fn owl_rl_matches_full() {
    let mut n = (0, 0);
    for seed in 1..25 {
        let (i, f) = differential(crate::OWL_RL_RULES, true, true, seed, 25);
        n = (n.0 + i, n.1 + f);
    }
    assert!(n.0 > n.1, "{n:?}");
}

/// A closure remembers lookups whether or not its base tier is shared: a tier it
/// holds alone takes them in place, and a shared one is copied, so the other holder
/// never sees them.
#[test]
fn closures_get_lookups_of_their_own() {
    let v = Vocab::new();
    let base: FxHashSet<Triple> = FxHashSet::default();
    let snap = set_default_graph(&v, &base);
    let terms = Terms::new(snap.clone());
    let tier = Arc::new(Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap());
    let alone = Closure::new(Graph::with_base(tier.clone()), terms).unwrap();
    // the graph and `tier` share it, so the closure copies it
    assert!(tier.lookups().is_none());
    assert!(alone.lookups().is_some());
    assert!(!Arc::ptr_eq(&alone.graph.base_arc().unwrap(), &tier));
    drop(alone);
    let g = Graph::with_base(tier);
    let before = Arc::as_ptr(&g.base_arc().unwrap());
    let c = Closure::new(g, Terms::new(snap)).unwrap();
    assert!(c.lookups().is_some());
    assert_eq!(Arc::as_ptr(&c.graph.base_arc().unwrap()), before);
}

/// The searches of a deletion round run in parallel when the run has threads, and one
/// after the other when it has one: both match a full run.
#[test]
fn serial_and_parallel_searches_match_full() {
    for threads in [1, 6] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        pool.install(|| {
            for seed in 30..38 {
                differential(crate::RDFS_RULES, false, false, seed, 15);
                differential(crate::OWL_RL_RULES, true, true, seed, 15);
            }
        });
    }
}

#[test]
fn jena_rules_match_full() {
    let rules = "@prefix ex: <http://ex.org/>.
            [chain: (?a ex:p0 ?b), (?b ex:p0 ?c), notEqual(?a, ?c) -> (?a ex:p1 ?c)]
            [lit: (?a ex:p2 ?v), isLiteral(?v), strConcat(?v, '!', ?w) -> (?a ex:p3 ?w)]
            [back: (?a ex:p3 ?w), regex(?w, '(.*)!', ?x) -> (?a ex:p4 ?x)]
            [num: (?a ex:p4 ?v), lessThan(?v, 10) -> (?a rdf:type ex:C0)]
            [sym: (?a ex:p1 ?b) -> (?b ex:p1 ?a)]
            [ty: (?a rdf:type ex:C0), (?a ?p ?b), notEqual(?p, rdf:type) -> (?b rdf:type ex:C1)]
            [any: (?a ?p ?b), (?p rdf:type owl:TransitiveProperty), (?b ?p ?c) -> (?a ?p ?c)]";
    for seed in 1..25 {
        differential(rules, true, false, seed, 25);
    }
}

#[test]
fn dispatch_routes_only_enabled_predicates_and_deduplicates_across_waves() {
    let store = Store::in_memory(StoreOptions::default());
    let terms = Terms::new(store.snapshot());
    let mut text = String::from("@prefix ex: <http://ex.org/>.\n");
    for i in 0..100 {
        text.push_str(&format!("[r{i}: (?x ex:p{i} ?y) -> (ex:a ex:q ex:b)]\n"));
    }
    text.push_str("[wild: (?x ?p ?y) -> (ex:b ex:q ex:a)]");
    let rules = compiled(&text, &terms);
    let id = |s: &str| {
        terms
            .id_for(&oxrdf::NamedNode::new_unchecked(format!("{EX}{s}")).into())
            .unwrap()
    };
    let (a, b, p, q) = (id("a"), id("b"), id("p0"), id("q"));
    let mut g = Graph::default();
    let dead: Vec<_> = (10_000..13_000).map(|n| [n, p, b]).collect();
    g.try_add_batch(dead.clone()).unwrap();
    g.try_add_batch(vec![[a, q, b], [b, q, a]]).unwrap();
    let mut c = Closure::new(g, terms).unwrap();
    let plans = Plans::new_without(&mut c.graph, &rules, |ri| ri == 1).unwrap();
    let lim = limits();
    let bodies = BodyIndex::new(&rules, &plans, &lim).unwrap();
    assert_eq!(bodies.by_pred.len(), 99);
    assert_eq!(bodies.by_pred[&p].len(), 1);
    assert_eq!(bodies.wildcard.len(), 1);
    let bound = Bound::new(&lim.budget, u64::MAX, usize::MAX);
    let (mut out, _held) =
        consequences(&c, &rules, &plans, &bodies, &dead, &lim, Some(&bound)).unwrap();
    out.sort_unstable();
    let mut expected = vec![[a, q, b], [b, q, a]];
    expected.sort_unstable();
    assert_eq!(out, expected);
    assert_eq!(bound.visits(), 2 * dead.len() as u64);
}

#[test]
fn dispatch_admits_before_growth_polls_and_releases_on_failure() {
    let store = Store::in_memory(StoreOptions::default());
    let terms = Terms::new(store.snapshot());
    let rules = compiled("[r: (?s ?p ?o) -> (?s ?p ?o)]", &terms);
    let mut g = Graph::default();
    let t = [10_000, 20_000, 30_000];
    g.try_add_batch(vec![t]).unwrap();
    let mut c = Closure::new(g, terms).unwrap();
    let plans = Plans::new(&mut c.graph, &rules).unwrap();
    let tiny = Limits {
        budget: Budget::new(Some(1)),
        ..limits()
    };
    assert!(BodyIndex::new(&rules, &plans, &tiny).is_err());
    let bodies = BodyIndex::new(&rules, &plans, &limits()).unwrap();
    let err = consequences(&c, &rules, &plans, &bodies, &[t], &tiny, None).unwrap_err();
    assert!(BudgetFailure::from_anyhow(&err).is_some());
    assert_eq!(tiny.budget.used(), 0);
    let cancel = Arc::new(AtomicBool::new(true));
    let lim = Limits {
        cancel: Some(cancel.clone()),
        ..limits()
    };
    let err = consequences(&c, &rules, &plans, &bodies, &[[0; 3]], &lim, None).unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    cancel.store(false, Ordering::Relaxed);
    let bound = Bound::new(&lim.budget, u64::MAX, 0);
    let err = consequences(&c, &rules, &plans, &bodies, &[t], &lim, Some(&bound)).unwrap_err();
    assert!(err.is::<Fallback>());
    assert_eq!(bound.visits(), 0);
    assert_eq!(lim.budget.used(), 0);
    let err = consequences_into(&c, &rules, &plans, &bodies, &[t], &lim, None, &mut |_| {
        anyhow::bail!("sink stopped")
    })
    .unwrap_err();
    assert_eq!(err.to_string(), "sink stopped");
    assert_eq!(lim.budget.used(), 0);
}

#[test]
fn dispatch_polls_while_sorting_and_grouping_unmatched_rows() {
    let mut graph = Graph::default();
    let dead: Vec<Triple> = (0..128).map(|n| [10_000 + n, 20_000, 30_000]).collect();
    graph.try_add_batch(dead.clone()).unwrap();
    let lim = limits();
    let plans = Plans::new(&mut graph, &[]).unwrap();
    let bodies = BodyIndex::new(&[], &plans, &lim).unwrap();
    let mut rows: Vec<_> = dead.iter().map(|t| graph.position(t).unwrap()).collect();
    // The sorted fast path checks once at entry and twice per adjacent pair.
    // Cancel first inside the sort, then inside the one long unmatched group.
    for stop_at in [32, 1 + 2 * (rows.len() - 1) + 32] {
        let calls = std::cell::Cell::new(0);
        let err = route_rows(
            &graph,
            &bodies,
            &mut rows,
            || {
                calls.set(calls.get() + 1);
                anyhow::ensure!(calls.get() != stop_at, "cancelled");
                Ok(())
            },
            |_, _, _| panic!("unmatched predicates must not schedule work"),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "cancelled");
        assert_eq!(calls.get(), stop_at);
    }
}
