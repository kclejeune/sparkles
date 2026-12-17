//! Work and closure against a fresh, all-premises evaluation at every step.
use super::*;
use crate::facts::Base;
use sparkles_core::id::Id;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::Store;
use std::collections::BTreeSet;

#[test]
fn swrl_delta_and_compiled_paths_match_reconstruction() {
    let store = Store::in_memory(Default::default());
    let mut input = String::from(
        r#"
        @prefix : <urn:path:> .
        @prefix s: <http://www.w3.org/2003/11/swrl#> .
        :x a s:Variable . :y a s:Variable . :z a s:Variable .
        [] a s:Imp ;
          s:body ( [ a s:IndividualPropertyAtom ; s:propertyPredicate :reach ;
                     s:argument1 :x ; s:argument2 :y ]
                   [ a s:IndividualPropertyAtom ; s:propertyPredicate :next ;
                     s:argument1 :y ; s:argument2 :z ] ) ;
          s:head ( [ a s:IndividualPropertyAtom ; s:propertyPredicate :reach ;
                     s:argument1 :x ; s:argument2 :z ] ) .
        :root :reach :n0 . :n3 :next [] . :unreachable :next :unknown .
    "#,
    );
    for i in 0..8 {
        input += &format!(":n{i} :next :n{} .\n", i + 1);
    }
    store
        .load(&[Source::from_bytes(
            input.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let budget = Budget::new(Some(4 << 20));
    let base = Arc::new(Base::new(store.snapshot(), &[Id::DEFAULT_GRAPH]).unwrap());
    let terms = Terms::new_in(store.snapshot(), &budget).unwrap();
    let (parsed, _credit) = crate::swrl::read_rules(&base, &terms, &budget, &|| Ok(())).unwrap();
    let mut warnings = WorkingWarnings::new(&budget);
    let rules = compile(&parsed, &terms, &mut warnings).unwrap();
    assert_eq!(rules.len(), 1);
    let limits = Limits {
        closures: true,
        ..crate::witness_limits(&budget, &Default::default())
    };
    let mut delta = Graph::with_base_in(base.clone(), &budget).unwrap();
    let mut ds = 0;
    let mut full_work = Vec::new();
    let mut delta_work = Vec::new();
    let mut specialized = 0;
    loop {
        let de = delta.len();
        let mut full = Graph::with_base_in(base.clone(), &budget).unwrap();
        full.add_batch(delta.facts());
        let mut evaluate = |g: &Graph, all: bool| {
            let mut facts = BTreeSet::new();
            let mut work = 0;
            for (ri, steps) in
                plan_iteration_with(g, &rules, all, ds, de, None, Some(&limits), None)
            {
                let rule = &rules[ri];
                if !all
                    && crate::tier::join::BinaryJoinSpec::detect(g, rule, &steps, None).is_some()
                {
                    specialized += 1;
                }
                let abort = AtomicBool::new(false);
                let mut ev = Eval::new(
                    g,
                    &terms,
                    rule,
                    &steps,
                    de,
                    &abort,
                    None,
                    100,
                    Mode::New,
                    &budget,
                );
                ev.run(0, &mut vec![0; rule.nvars], None);
                assert!(ev.err.is_none());
                work += ev.stats[1];
                facts.extend(ev.take_out().0.into_iter().filter(|t| !g.contains(t)));
            }
            (work, facts)
        };
        let (reference, expected) = evaluate(&full, true);
        let (incremental, actual) = evaluate(&delta, ds == 0);
        assert_eq!(expected, actual);
        full_work.push(reference);
        delta_work.push(incremental);
        ds = de;
        if actual.is_empty() {
            break;
        }
        assert_eq!(delta.add_batch(actual), 1);
    }
    let mut compiled = Graph::with_base_in(base, &budget).unwrap();
    run(&mut compiled, &rules, &terms, &limits, None).unwrap();
    assert_eq!(
        compiled.facts().collect::<BTreeSet<_>>(),
        delta.facts().collect()
    );
    assert_eq!(compiled.derived_len(), 8);
    assert_eq!(specialized, 8);
    assert!(delta_work.iter().sum::<u64>() < full_work.iter().sum::<u64>());
    eprintln!("SWRL matched premises by round, delta {delta_work:?}, reconstruction {full_work:?}");
}

#[test]
fn admission_keeps_first_occurrences_and_refuses_before_mutation() {
    let mut graph = Graph::default();
    graph.add([1, 2, 3]);
    let budget = Budget::new(Some(1 << 20));
    let limits = Limits {
        relations: RelationRows::Exact,
        ..crate::witness_limits(&budget, &Default::default())
    };
    let rows = vec![
        (0, vec![[1, 2, 3], [4, 2, 3], [4, 2, 3]]),
        (1, vec![[4, 2, 3], [5, 2, 3]]),
    ];
    assert!(!admit_facts(&graph, &mut rows.clone(), 1, &limits, true).unwrap());
    assert_eq!(graph.len(), 1);
    assert_eq!(budget.used(), 0);
    let mut batch = rows.clone();
    assert!(admit_facts(&graph, &mut batch, 2, &limits, true).unwrap());
    assert_eq!(batch, vec![(0, vec![[4, 2, 3]]), (1, vec![[5, 2, 3]])]);
    graph
        .append_admitted(
            batch.into_iter().map(|(_, v)| v),
            Held::new(&budget),
            || false,
            || unreachable!(),
        )
        .unwrap();
    assert_eq!(
        graph.facts().collect::<Vec<_>>(),
        vec![[1, 2, 3], [4, 2, 3], [5, 2, 3]]
    );
    assert!(admit_facts(&graph, &mut rows.clone(), 0, &limits, true).unwrap());
    assert_eq!(budget.used(), 0);
}
