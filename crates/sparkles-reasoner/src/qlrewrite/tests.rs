use super::*;

const EX: &str = "http://ex.org/";

fn tbox(ttl: &str) -> Tbox {
    let triples: Vec<oxrdf::Triple> = oxttl::TurtleParser::new()
        .for_slice(ttl.as_bytes())
        .map(|t| t.unwrap())
        .collect();
    Tbox::from_triples(triples)
}

fn parse(q: &str) -> Query {
    spargebra::SparqlParser::new().parse_query(q).unwrap()
}

fn rewritten(ttl: &str, q: &str, max: usize) -> Rewritten {
    let t = tbox(&format!(
        "@prefix ex: <{EX}> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
         ex:teaches a owl:ObjectProperty . ex:advises a owl:ObjectProperty . \
         ex:taughtBy a owl:ObjectProperty . ex:lectures a owl:ObjectProperty . \
         ex:headOf a owl:ObjectProperty . {ttl}"
    ));
    rewrite_query(
        &parse(&format!("PREFIX ex: <{EX}> {q}")),
        &[],
        &t,
        max,
        None,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap()
}

fn branches(r: &Rewritten) -> Vec<u64> {
    r.nodes
        .iter()
        .filter_map(|n| n.counters.as_ref()?.get("branches")?.as_u64())
        .collect()
}

#[test]
fn a_class_takes_its_subclasses_and_the_domains_and_ranges_that_imply_it() {
    let r = rewritten(
        "ex:Professor rdfs:subClassOf ex:Person . ex:teaches rdfs:domain ex:Person . \
         ex:advises rdfs:range ex:Person .",
        "SELECT ?x { ?x a ex:Person }",
        1024,
    );
    // Person(x), Professor(x), teaches(x, _), advises(_, x)
    assert_eq!(branches(&r), vec![4]);
    assert!(r.derive.is_empty());
}

#[test]
fn an_existential_answers_an_undistinguished_variable_only() {
    let onto = "ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
                owl:someValuesFrom owl:Thing ] .";
    // ASK: ?c is not distinguished, so Professor(ann) implies teaches(ann, _)
    let r = rewritten(onto, "ASK { ex:ann ex:teaches ?c }", 1024);
    assert_eq!(branches(&r), vec![2]);
    // SELECT ?c: ?c is distinguished, and no inclusion applies to teaches(ann, ?c)
    let r = rewritten(onto, "SELECT ?c { ex:ann ex:teaches ?c }", 1024);
    assert!(branches(&r).is_empty());
    // a filter makes ?c distinguished too
    let r = rewritten(
        onto,
        "SELECT ?x { ?x ex:teaches ?c FILTER(?c != ex:a) }",
        1024,
    );
    assert!(branches(&r).is_empty());
    // COUNT(*) counts every solution, so every variable is distinguished
    let r = rewritten(onto, "SELECT (COUNT(*) AS ?n) { ?x ex:teaches ?c }", 1024);
    assert!(branches(&r).is_empty());
}

#[test]
fn a_qualified_existential_joins_through_its_filler_and_drops_the_fresh_property() {
    let r = rewritten(
        "ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
         owl:someValuesFrom ex:Course ] .",
        "SELECT ?x { ?x ex:teaches ?c . ?c a ex:Course }",
        1024,
    );
    // teaches(x, c) ∧ Course(c), and Professor(x) through the fresh property
    assert_eq!(branches(&r), vec![2]);
    let sse = r.query.to_sse();
    assert!(sse.contains("<http://ex.org/Professor>"), "{sse}");
}

#[test]
fn inverse_and_sub_properties_swap_and_rename_positions() {
    let r = rewritten(
        "ex:taughtBy owl:inverseOf ex:teaches . ex:lectures rdfs:subPropertyOf ex:teaches .",
        "SELECT ?x ?c { ?x ex:teaches ?c }",
        1024,
    );
    assert_eq!(branches(&r), vec![3]);
    let sse = r.query.to_sse();
    assert!(
        sse.contains("(triple ?c <http://ex.org/taughtBy> ?x)"),
        "{sse}"
    );
}

#[test]
fn a_rewriting_past_the_bound_is_left_for_derivation() {
    // Independent heterogeneous factors fold into O(k) branches instead of 41 * 41 = 1,681,
    // so they rewrite cleanly at max = 100 and fall back only past their residual cap (max = 2).
    let mut onto = String::new();
    for i in 0..40 {
        onto.push_str(&format!(
            "ex:p{i} a owl:ObjectProperty ; rdfs:domain ex:A . \
             ex:q{i} a owl:ObjectProperty ; rdfs:domain ex:B . "
        ));
    }
    let r = rewritten(&onto, "SELECT ?x ?y { ?x a ex:A . ?y a ex:B }", 100);
    assert_eq!(branches(&r), vec![4]);
    assert!(r.derive.is_empty());

    let r = rewritten(&onto, "SELECT ?x ?y { ?x a ex:A . ?y a ex:B }", 2);
    assert!(branches(&r).is_empty());
    assert_eq!(r.derive.len(), 1);
    assert!(
        r.warnings.iter().any(|w| w.contains("budget.maxUnion")),
        "{:?}",
        r.warnings
    );
}

#[test]
fn patterns_outside_the_procedure_are_left_for_derivation() {
    let onto = "ex:Professor rdfs:subClassOf ex:Person .";
    for q in [
        "SELECT ?x ?p { ?x ?p ex:Person }",
        "SELECT ?x ?c { ?x a ?c }",
        "SELECT ?x ?y { ?x rdfs:subClassOf ?y }",
        "SELECT ?x { ?x a owl:Thing }",
    ] {
        let q = format!(
            "PREFIX owl: <http://www.w3.org/2002/07/owl#> \
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> {q}"
        );
        let r = rewritten(onto, &q, 1024);
        assert_eq!(r.derive.len(), 1, "{q}");
    }
    // a pattern no inclusion touches stays as written and is not derived
    let r = rewritten(onto, "SELECT ?x ?y { ?x ex:knows ?y }", 1024);
    assert!(r.derive.is_empty() && branches(&r).is_empty());
    assert!(
        r.query
            .to_sse()
            .contains("(bgp (triple ?x <http://ex.org/knows> ?y))")
    );
}

#[test]
fn axioms_outside_owl_2_ql_are_listed_and_ignored() {
    let r = rewritten(
        "ex:Chair owl:equivalentClass [ owl:intersectionOf ( ex:Person \
         [ a owl:Restriction ; owl:onProperty ex:headOf ; owl:someValuesFrom ex:Department ] ) ] . \
         ex:Professor rdfs:subClassOf ex:Person .",
        "SELECT ?x { ?x a ex:Person }",
        1024,
    );
    assert_eq!(branches(&r), vec![2]);
    assert!(
        r.warnings.iter().any(|w| w.contains("outside OWL 2 QL")),
        "{:?}",
        r.warnings
    );
}

#[test]
fn unification_binds_distinguished_variables_again() {
    // Shared non-distinguished witness `?c` forces `R(?y, ?c) ∧ R(?z, ?c)` to unify and
    // re-bind distinguished `?y` and `?z` with `Assign` (`LET`).
    let t = tbox(&format!(
        "@prefix ex: <{EX}> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
         @prefix owl: <http://www.w3.org/2002/07/owl#> . ex:q a owl:ObjectProperty . \
         ex:r a owl:ObjectProperty . ex:q rdfs:subPropertyOf ex:r . \
         ex:W a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:q ; \
             owl:someValuesFrom owl:Thing ] ."
    ));
    let q = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?y ?z {{ ?y ex:r ?c . ?z ex:r ?c }}"
    ));
    let r = rewrite_query(&q, &[], &t, 1024, None, &|| Ok(()))
        .unwrap()
        .unwrap();
    let sse = r.query.to_sse();
    assert!(
        sse.contains("(assign ((?z ?y))") || sse.contains("(assign ((?y ?z))"),
        "{sse}"
    );
}

#[test]
fn terminology_that_is_no_owl_axiom_is_reported() {
    // a restriction node without its property maps to no OWL axiom and states no
    // inclusion between named classes or properties
    let r = rewritten(
        "ex:x owl:someValuesFrom ex:B .",
        "SELECT ?x ?y { ?x ex:u ?y }",
        1024,
    );
    assert!(branches(&r).is_empty());
    assert!(
        r.warnings.iter().any(|w| w.contains("not OWL axioms")),
        "{:?}",
        r.warnings
    );
}

/// Item 985: a triple about an undeclared property still states a DL-Lite inclusion,
/// which the rewriting uses instead of dropping it.
#[test]
fn a_triple_about_an_undeclared_property_is_used() {
    let r = rewritten(
        "ex:q rdfs:subPropertyOf ex:r .",
        "SELECT ?x ?y { ?x ex:r ?y }",
        1024,
    );
    assert_eq!(branches(&r), vec![2]);
    assert!(
        !r.warnings.iter().any(|w| w.contains("not OWL axioms")),
        "{:?}",
        r.warnings
    );
    let t = tbox(&format!(
        "@prefix ex: <{EX}> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
         @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> . \
         ex:q rdfs:subPropertyOf ex:r . ex:u rdfs:domain ex:D . ex:u rdfs:range ex:R . \
         ex:v rdfs:range xsd:integer . ex:w owl:inverseOf ex:u . \
         ex:s a owl:SymmetricProperty ."
    ));
    // the reader types most of the properties from their use, and the subproperty
    // triple of two properties it cannot type is read here
    assert_eq!(t.unmapped, 0, "{t:?}");
    assert!(t.untyped >= 1, "{t:?}");
    // the domain, the range and the inverse are used, and the datatype range changes
    // nothing
    for (q, n) in [
        ("SELECT ?x { ?x a ex:D }", 3),
        ("SELECT ?x { ?x a ex:R }", 3),
        ("SELECT ?x ?y { ?x ex:u ?y }", 2),
        ("SELECT ?x ?y { ?x ex:s ?y }", 2),
    ] {
        let r = rewrite_query(
            &parse(&format!("PREFIX ex: <{EX}> {q}")),
            &[],
            &t,
            1024,
            None,
            &|| Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(branches(&r), vec![n], "{q}");
    }
}

fn rewrite_text(t: &Tbox, q: &str) -> Rewritten {
    rewrite_query(
        &parse(&format!(
            "PREFIX ex: <{EX}> PREFIX owl: <http://www.w3.org/2002/07/owl#> {q}"
        )),
        &[],
        t,
        1024,
        None,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap()
}

const PREFIXES: &str = "@prefix ex: <http://ex.org/> . \
    @prefix owl: <http://www.w3.org/2002/07/owl#> . \
    @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
    @prefix xsd: <http://www.w3.org/2001/XMLSchema#> . ";

/// Item 985: `P(x, y)` of a reflexive property `P` is also answered by every individual
/// `x` with `y` bound to it, and `P(a, a)` of a named individual holds outright.
#[test]
fn a_reflexive_property_relates_every_individual_to_itself() {
    let t = tbox(&format!(
        "{PREFIXES} ex:knows a owl:ObjectProperty , owl:ReflexiveProperty ."
    ));
    assert!(t.extended && t.reflexive.len() == 1, "{t:?}");
    assert!(t.unused.is_empty(), "{:?}", t.unused);
    let r = rewrite_text(&t, "SELECT ?x ?y { ?x ex:knows ?y }");
    assert_eq!(branches(&r), vec![2]);
    let sse = r.query.to_sse();
    // the individuals of the stored facts, and the second variable bound to the first
    assert!(sse.contains("strstarts"), "{sse}");
    assert!(
        sse.contains("(assign ((?y ?x))") || sse.contains("(assign ((?x ?y))"),
        "{sse}"
    );
    // a named individual is related to itself, whatever the data: the branch has no atom
    let r = rewrite_text(&t, "ASK { ex:peter ex:knows ex:peter }");
    assert_eq!(branches(&r), vec![1], "{}", r.query.to_sse());
    // a subproperty of a reflexive property is not reflexive, and its super is
    let t = tbox(&format!(
        "{PREFIXES} ex:knows a owl:ObjectProperty , owl:ReflexiveProperty . \
         ex:meets a owl:ObjectProperty . ex:knows rdfs:subPropertyOf ex:meets ."
    ));
    // Both stored predicates share a table beside the reflexive branch.
    let q = "SELECT ?x ?y { ?x ex:meets ?y }";
    let r = rewrite_text(&t, q);
    assert_eq!(branches(&r), vec![2]);
    let sse = r.query.to_sse();
    assert!(
        sse.contains("(table ") && sse.contains("knows") && sse.contains("meets"),
        "{sse}"
    );
    let store = test_store(
        "ex:knows a owl:ObjectProperty , owl:ReflexiveProperty .
         ex:meets a owl:ObjectProperty . ex:knows rdfs:subPropertyOf ex:meets .
         ex:a ex:knows ex:b ; ex:meets ex:b . ex:b ex:meets ex:c .",
    );
    for query in [
        q,
        "SELECT ?x ?y { VALUES ?x { UNDEF ex:a ex:a } ?x ex:meets ?y }",
    ] {
        assert_eq!(
            sorted_rows(&run_sparql(&store, query, &ql_opts(2))),
            sorted_rows(&run_flat_ql(&store, query, 1024, vec![])),
        );
    }
}

/// Item 985: `owl:Thing ⊑ A` makes every individual an `A`, and an existential with
/// `owl:Thing` on the left does the same for its property.
#[test]
fn owl_thing_on_the_left_answers_every_individual() {
    let t = tbox(&format!(
        "{PREFIXES} ex:A a owl:Class . owl:Thing rdfs:subClassOf ex:A . \
         ex:p a owl:ObjectProperty . owl:Thing rdfs:subClassOf \
         [ a owl:Restriction ; owl:onProperty ex:p ; owl:someValuesFrom owl:Thing ] ."
    ));
    assert!(t.unused.is_empty(), "{:?}", t.unused);
    let r = rewrite_text(&t, "SELECT ?x { ?x a ex:A }");
    assert_eq!(branches(&r), vec![2]);
    assert!(r.query.to_sse().contains("strstarts"));
    // every individual has an unnamed p-successor
    let r = rewrite_text(&t, "SELECT ?x { ?x ex:p ?y }");
    assert_eq!(branches(&r), vec![2]);
    // a named individual is an A outright
    let r = rewrite_text(&t, "ASK { ex:a a ex:A }");
    assert_eq!(branches(&r), vec![1]);
}

/// Item 985: a data existential with a datatype on the left reads the values of the
/// property, and of its subproperties, in that datatype's value space.
#[test]
fn a_datatype_existential_on_the_left_filters_its_values() {
    let t = tbox(&format!(
        "{PREFIXES} ex:age a owl:DatatypeProperty . ex:years a owl:DatatypeProperty ; \
         rdfs:subPropertyOf ex:age . ex:Aged a owl:Class . \
         [ a owl:Restriction ; owl:onProperty ex:age ; \
           owl:someValuesFrom xsd:nonNegativeInteger ] rdfs:subClassOf ex:Aged ."
    ));
    assert!(t.unused.is_empty(), "{:?}", t.unused);
    let r = rewrite_text(&t, "SELECT ?x { ?x a ex:Aged }");
    // Aged(x), age(x, v ∈ nonNegativeInteger), years(x, v ∈ nonNegativeInteger)
    assert_eq!(branches(&r), vec![3]);
    let sse = r.query.to_sse();
    assert!(sse.contains("datatype"), "{sse}");
    assert!(
        sse.contains("<http://www.w3.org/2001/XMLSchema#int>"),
        "{sse}"
    );
    // a superclass's existential with the same datatype implies it
    let t = tbox(&format!(
        "{PREFIXES} ex:age a owl:DatatypeProperty . ex:Aged a owl:Class . ex:Adult a owl:Class . \
         [ a owl:Restriction ; owl:onProperty ex:age ; owl:someValuesFrom xsd:integer ] \
             rdfs:subClassOf ex:Aged . \
         ex:Adult rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:age ; \
             owl:someValuesFrom xsd:integer ] ."
    ));
    assert_eq!(
        branches(&rewrite_text(&t, "SELECT ?x { ?x a ex:Aged }")),
        vec![3]
    );
    let (members, range) = datatype_members("http://www.w3.org/2001/XMLSchema#byte");
    assert!(members.contains(&"http://www.w3.org/2001/XMLSchema#integer".to_string()));
    assert_eq!(range, Some((Some(-128), Some(127))));
}

/// Item 985: a variable is distinguished by the algebraic scope of its pattern, not by
/// its name over the whole query.
#[test]
fn a_variable_is_distinguished_by_its_scope() {
    let onto = "ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
                owl:someValuesFrom owl:Thing ] . \
                ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:advises ; \
                owl:someValuesFrom owl:Thing ] .";
    // the two branches of a union do not join on ?c, which nothing above them reads
    let r = rewritten(
        onto,
        "SELECT ?x { { ?x ex:teaches ?c } UNION { ?x ex:advises ?c } }",
        1024,
    );
    assert_eq!(branches(&r), vec![2, 2]);
    // ?c of a subquery is another variable than ?c outside it
    let r = rewritten(
        onto,
        "SELECT ?x ?c { { SELECT ?x { ?x ex:teaches ?c } } BIND(ex:k AS ?c) }",
        1024,
    );
    assert_eq!(branches(&r), vec![2]);
    // EXISTS reads only the variables the row holds
    let r = rewritten(
        onto,
        "SELECT ?x { ?x a ex:Professor FILTER EXISTS { ?x ex:teaches ?c } }",
        1024,
    );
    assert_eq!(branches(&r), vec![2]);
    // a join, an optional part, a filter, an ordering or a group reads the variable
    for q in [
        "SELECT ?x { ?x ex:teaches ?c . ?c ex:name ?n }",
        "SELECT ?x { ?x ex:teaches ?c OPTIONAL { ?c ex:name ?n } }",
        "SELECT ?x { ?x ex:teaches ?c FILTER(?c != ex:k) }",
        "SELECT ?x { ?x ex:teaches ?c } ORDER BY ?c",
        "SELECT ?x (COUNT(?c) AS ?n) { ?x ex:teaches ?c } GROUP BY ?x",
        "SELECT (COUNT(*) AS ?n) { ?x ex:teaches ?c }",
        "SELECT ?x { ?x ex:advises ?y { SELECT ?y ?c { ?y ex:teaches ?c } } }",
    ] {
        let r = rewritten(onto, q, 1024);
        assert!(
            branches(&r)
                .iter()
                .all(|&n| n != 2 || q.contains("advises")),
            "{q}: {:?}",
            branches(&r)
        );
        assert!(
            !r.query.to_sse().contains("antijoin") || q.contains("advises"),
            "{q}"
        );
    }
    // a projection that drops ?c ends its scope, so a subquery that does not project it
    // leaves it to unnamed individuals even when the outer query has a ?c
    let r = rewritten(
        onto,
        "SELECT ?x ?c { { SELECT ?x { ?x ex:teaches ?c } } ?x ex:name ?c }",
        1024,
    );
    assert_eq!(branches(&r), vec![2]);
}

/// Item 985: rows left to unnamed individuals are dropped by one anti-join against the
/// values of the wider groups, not by a `NOT EXISTS` evaluated per row.
#[test]
fn rows_left_to_unnamed_individuals_take_one_anti_join() {
    let r = rewritten(
        "ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
         owl:someValuesFrom owl:Thing ] .",
        "SELECT ?x { ?x ex:teaches ?c }",
        1024,
    );
    let sse = r.query.to_sse();
    assert!(sse.contains("(antijoin"), "{sse}");
    assert!(!sse.contains("notexists"), "{sse}");
}

/// Item 985: the rewritten patterns read the named input graphs beside the default graph.
#[test]
fn rewritten_patterns_read_the_named_input_graphs() {
    let t = subclass_tbox();
    let g = NamedNode::new_unchecked("http://ex.org/g");
    let r = rewrite_query_reading(
        &parse(&format!("PREFIX ex: <{EX}> SELECT ?s {{ ?s a ex:A }}")),
        &[],
        &t,
        std::slice::from_ref(&g),
        1024,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    let sse = r.query.to_sse();
    assert!(
        sse.contains("(graph <urn:x-sparkles:reasoning-input:http://ex.org/g>"),
        "{sse}"
    );
    assert_eq!(r.inputs, vec![g]);
    assert_eq!(branches(&r), vec![2]);
}

#[test]
fn factored_graph_names_are_admitted_per_pattern_and_released() {
    use sparkles_core::sparql::pool::QueryPool;
    use sparkles_core::sparql::reasoning::INPUT_GRAPH_PREFIX;

    let t = tbox(&format!(
        "{PREFIXES} ex:A a owl:Class . ex:B a owl:Class . ex:C a owl:Class .
         ex:A1 a owl:Class ; rdfs:subClassOf ex:A .
         ex:B1 a owl:Class ; rdfs:subClassOf ex:B .
         ex:C1 a owl:Class ; rdfs:subClassOf ex:C ."
    ));
    let short = NamedNode::new_unchecked("urn:g");
    let long = NamedNode::new_unchecked(format!("urn:{}", "g".repeat(64 * 1024)));
    // Three independent VALUES shapes, then the flat two-branch single-atom path.
    for (body, copies, tables) in [("?x a ex:A, ex:B, ex:C", 3, 3), ("?x a ex:A", 2, 0)] {
        let query = parse(&format!("PREFIX ex: <{EX}> SELECT ?x {{ {body} }}"));
        let rewrite = |graph: &NamedNode, budget: &Arc<crate::budget::Budget>| {
            rewrite_query_in_budget_with_extensions(
                &query,
                &[],
                &t,
                std::slice::from_ref(graph),
                DEFAULT_MAX_UNION,
                budget,
                None,
                None,
                &|| Ok(()),
            )
        };
        let pool = QueryPool::new(2 << 20);
        let budget = crate::budget::Budget::with_parent(Some(2 << 20), Some(pool.work_parent()));
        let guarded = rewrite(&long, &budget).unwrap().unwrap();
        let algebra = guarded.rewritten.query.to_sse();
        assert_eq!(algebra.matches("(table ").count(), tables);
        assert_eq!(algebra.matches(INPUT_GRAPH_PREFIX).count(), copies);
        assert_eq!(
            guarded.rewritten.inputs.as_slice(),
            std::slice::from_ref(&long)
        );
        let payload =
            copies * (INPUT_GRAPH_PREFIX.len() + long.as_str().len()) + long.as_str().len();
        assert!(budget.used() >= payload);
        assert!(pool.granted() >= payload as u64);
        drop(guarded);
        assert_eq!(budget.used(), 0);
        drop(budget);
        assert_eq!(pool.granted(), 0);

        // Enough for a retained long name and one expansion, too little for all.
        let pool = QueryPool::new(160 * 1024);
        let budget = crate::budget::Budget::with_parent(Some(2 << 20), Some(pool.work_parent()));
        drop(rewrite(&short, &budget).unwrap().unwrap());
        assert_eq!(budget.used(), 0);
        let err = rewrite(&long, &budget).unwrap_err();
        assert!(matches!(err, sparkles_core::Error::BudgetExceeded(b)
            if b.kind == sparkles_core::BudgetKind::ServerMemory));
        assert_eq!(budget.used(), 0);
        drop(budget);
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn factored_graph_names_cover_witness_copies_and_live_originals() {
    use sparkles_core::sparql::reasoning::INPUT_GRAPH_PREFIX;

    let t = tbox(&format!(
        "{PREFIXES} ex:A a owl:Class . ex:B a owl:Class . ex:p a owl:ObjectProperty .
         ex:W a owl:Class ; rdfs:subClassOf [ a owl:Restriction ;
             owl:onProperty ex:p ; owl:someValuesFrom ex:B ] ."
    ));
    let q = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?x {{ ?x a ex:A . ?y a ex:B }}"
    ));
    let graph = NamedNode::new_unchecked(format!("urn:{}", "g".repeat(64 * 1024)));
    let budget = crate::budget::Budget::new(Some(2 << 20));
    let guarded = rewrite_query_in_budget_with_extensions(
        &q,
        &[],
        &t,
        std::slice::from_ref(&graph),
        DEFAULT_MAX_UNION,
        &budget,
        None,
        None,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    let algebra = guarded.rewritten.query.to_sse();
    assert!(algebra.contains("(antijoin"));
    let names = algebra.matches(INPUT_GRAPH_PREFIX).count();
    let name_bytes = INPUT_GRAPH_PREFIX.len() + graph.as_str().len();
    assert!(budget.used() >= names * name_bytes + graph.as_str().len());
    // Original branches move to the union. The exclusion alone is copied.
    assert!(budget.peak() < budget.used() + 2 * name_bytes);
    drop(guarded);
    assert_eq!(budget.used(), 0);
}

/// Item 985: the fallback's rules are the inclusions of the OWL 2 QL axioms, and no
/// axiom outside the profile gives one.
#[test]
fn the_fallback_rules_hold_only_the_ql_inclusions() {
    let t = tbox(&format!(
        "{PREFIXES} ex:A a owl:Class . ex:B a owl:Class . ex:p a owl:ObjectProperty . \
         ex:q a owl:ObjectProperty . ex:t a owl:ObjectProperty , owl:TransitiveProperty . \
         ex:B rdfs:subClassOf ex:A . ex:p rdfs:domain ex:A . ex:q rdfs:subPropertyOf ex:p . \
         ex:q owl:inverseOf ex:r . ex:r a owl:ObjectProperty . \
         ex:C owl:equivalentClass [ owl:intersectionOf ( ex:A ex:B ) ] ."
    ));
    assert!(t.outside_count >= 2, "{t:?}");
    let f = t.fallback_rules();
    assert!(
        f.text
            .contains("(?x rdf:type <http://ex.org/B>) -> (?x rdf:type <http://ex.org/A>)")
    );
    assert!(
        f.text
            .contains("(?x <http://ex.org/p> ?y) -> (?x rdf:type <http://ex.org/A>)")
    );
    assert!(
        f.text
            .contains("(?x <http://ex.org/q> ?y) -> (?x <http://ex.org/p> ?y)")
    );
    assert!(
        f.text
            .contains("(?x <http://ex.org/r> ?y) -> (?y <http://ex.org/q> ?x)")
    );
    assert!(!f.text.contains("ex.org/t>"), "{}", f.text);
    assert!(!f.text.contains("ex.org/C>"), "{}", f.text);
    assert_eq!(f.rules.len(), f.text.lines().count());
    // made once per TBox
    assert!(Arc::ptr_eq(&f, &t.fallback_rules()));
}

/// Item 985: the kept TBox serves the commits that change no terminology triple of the
/// input graphs, and a commit that changes one reads the axioms again and records the
/// commit of the check.
#[test]
fn the_profile_check_runs_again_on_each_ontology_change() {
    let s = test_store(
        "ex:A a owl:Class . ex:B a owl:Class . ex:B rdfs:subClassOf ex:A . ex:b a ex:B .",
    );
    let _kept = KEPT_TEST_LOCK.lock();
    let pinned = s.snapshot();
    let at = |snap: Arc<sparkles_core::store::Snapshot>| SessionRead {
        snap,
        readable: None,
        stop: Arc::new(|| Ok(())),
        max_memory: None,
        memory_parent: None,
        no_cache: false,
    };
    let req = |s: &sparkles_core::store::Store| at(s.snapshot());
    let budget = crate::budget::Budget::with_parent(None, None);
    let inputs = crate::Inputs::default();
    let first = tbox_charged(&req(&s), &inputs, &budget).unwrap();
    let c0 = s.snapshot().commit;
    assert_eq!(first.checked_at, c0);
    // a data commit keeps the TBox and its check
    let update = |s: &sparkles_core::store::Store, u: &str| {
        sparkles_core::sparql::update::update(
            s,
            &format!("PREFIX ex: <{EX}> PREFIX owl: <http://www.w3.org/2002/07/owl#> {u}"),
            &Default::default(),
        )
        .unwrap();
    };
    update(&s, "INSERT DATA { ex:c a ex:B . ex:c ex:p ex:d }");
    let second = tbox_charged(&req(&s), &inputs, &budget).unwrap();
    assert!(Arc::ptr_eq(&first.tbox, &second.tbox));
    assert_eq!(second.checked_at, c0);
    // a terminology commit runs the check again, which finds an axiom outside OWL 2 QL
    update(&s, "INSERT DATA { ex:p a owl:TransitiveProperty }");
    let c2 = s.snapshot().commit;
    let third = tbox_charged(&req(&s), &inputs, &budget).unwrap();
    assert!(!Arc::ptr_eq(&first.tbox, &third.tbox));
    assert_eq!(third.checked_at, c2);
    assert_eq!(third.outside_count, 1);
    // and so does one that removes it
    update(&s, "DELETE DATA { ex:p a owl:TransitiveProperty }");
    let fourth = tbox_charged(&req(&s), &inputs, &budget).unwrap();
    assert_eq!(fourth.outside_count, 0);
    assert!(fourth.checked_at > c2);
    let again = tbox_charged(&req(&s), &inputs, &budget).unwrap();
    assert!(Arc::ptr_eq(&fourth.tbox, &again.tbox));
    // a snapshot of an earlier commit gets the axioms of its own terminology
    let back = tbox_charged(&at(pinned), &inputs, &budget).unwrap();
    assert_eq!(back.outside_count, 0);
    assert_eq!(back.checked_at, c0);
}

/// A rewriting that passes `budget.maxUnion` gives its memory back, so many such patterns
/// fall back under a budget that each fits.
#[test]
fn an_abandoned_rewriting_releases_its_memory() {
    let mut onto = String::from(
        "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . ex:A a owl:Class . ",
    );
    for i in 0..12 {
        onto.push_str(&format!(
            "ex:p{i} a owl:ObjectProperty ; rdfs:domain ex:A . "
        ));
    }
    let t = tbox(&onto);
    let groups: Vec<String> = (0..20)
        .map(|i| format!("{{ ?x{i} a ex:A . ?y{i} a ex:A }}"))
        .collect();
    let q = parse(&format!(
        "PREFIX ex: <{EX}> SELECT * {{ {} }}",
        groups.join(" UNION ")
    ));
    // Each BGP has 4 irreducible alternatives (A + VALUES p* on ?x and on ?y), exceeding max = 2.
    let r = rewrite_query(&q, &[], &t, 2, Some(128 * 1024), &|| Ok(()))
        .unwrap()
        .unwrap();
    assert_eq!(r.derive.len(), 20);
}

/// A copy of a branch is charged with the names of the variables its bindings give a
/// value, which unification can leave in no triple pattern.
#[test]
fn a_copy_is_charged_with_the_names_it_binds() {
    let t = tbox(&format!(
        "@prefix ex: <{EX}> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
         ex:A a owl:Class . ex:p a owl:ObjectProperty . \
         ex:A rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p ; \
         owl:someValuesFrom owl:Thing ] ."
    ));
    let long = "v".repeat(64 * 1024);
    let q = parse(&format!(
        "PREFIX ex: <{EX}> ASK {{ ?{long} ex:p ?o . ex:a ex:p ?o }}"
    ));
    // the reduced branch binds the long name and holds it in no pattern
    let mut rw_bytes = 0;
    let r = rewrite_query(&q, &[], &t, 1024, Some(u64::MAX), &|| Ok(()))
        .unwrap()
        .unwrap();
    assert!(!r.nodes.is_empty());
    let b = Rendered {
        patterns: vec![],
        values: vec![],
        binds: vec![(
            0,
            Expression::NamedNode(NamedNode::new_unchecked(format!("{EX}a"))),
        )],
        bind_names: long.len(),
        extra: vec![],
        filters: vec![],
    };
    rw_bytes += b.bytes();
    assert!(rw_bytes >= long.len(), "{rw_bytes}");
}

/// A literal binding's language tag is charged too.
#[test]
fn a_copy_is_charged_with_a_bound_literals_language() {
    let tag = format!("x-{}", "abcdefgh-".repeat(4000).trim_end_matches('-'));
    let lit = oxrdf::Literal::new_language_tagged_literal_unchecked("x", tag.as_str());
    let b = Rendered {
        patterns: vec![],
        values: vec![],
        binds: vec![(0, Expression::Literal(lit))],
        bind_names: 0,
        extra: vec![],
        filters: vec![],
    };
    assert!(b.bytes() >= tag.len(), "{}", b.bytes());
}

/// Each temporary rendered branch must be admitted against `groups_held` BEFORE allocating
/// owned patterns, bindings, or fresh variables (`self.fresh_var()`).
#[test]
fn temporary_branch_is_admitted_before_rendering_or_fresh_var_allocation() {
    let long_prop = format!("p_{}", "x".repeat(16 * 1024));
    let t = tbox(&format!(
        "@prefix ex: <{EX}> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
         ex:A a owl:Class . ex:{long_prop} a owl:ObjectProperty ; rdfs:domain ex:A ."
    ));
    let patterns = vec![TriplePattern {
        subject: TermPattern::Variable(Variable::new_unchecked("s")),
        predicate: NamedNodePattern::NamedNode(oxrdf::vocab::rdf::TYPE.into()),
        object: TermPattern::NamedNode(NamedNode::new_unchecked(format!("{EX}A"))),
    }];

    // 4 KiB pool easily admits PerfectRef's two compact Cqs (~200 B) and the tiny first
    // branch (?s a ex:A), but cannot admit rendering the second branch (?s ex:p_<16 KiB> ?__ql1).
    let pool = sparkles_core::sparql::pool::QueryPool::new(4 * 1024);
    let budget =
        crate::budget::Budget::with_parent(Some(16 * 1024 * 1024), Some(pool.work_parent()));
    let mut counts = FxHashMap::default();
    counts.insert("?s".to_string(), 2);
    let stop = || Ok(());
    let mut rw = Rewriter {
        tbox: &t,
        max_union: DEFAULT_MAX_UNION,
        stop: &stop,
        extensions: None,
        bound: FxHashMap::default(),
        counts,
        graphs: &[],
        graph_bytes: 0,
        fresh: 0,
        path_warned: false,
        derive: Vec::new(),
        nodes: Vec::new(),
        warnings: Vec::new(),
        emitted_held: crate::budget::Held::new(&budget),
        snap: None,
        store_default: false,
        budget: budget.clone(),
    };
    let mut needed = Needed::default();
    needed.vars.insert("s".into());
    let err = match rw.bgp(&patterns, &needed) {
        Ok(_) => panic!("expected ServerMemory refusal on large temporary branch"),
        Err(err) => err,
    };
    assert!(
        matches!(
            err,
            sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
                kind: sparkles_core::BudgetKind::ServerMemory,
                ..
            })
        ),
        "expected ServerMemory refusal, got: {err:?}"
    );
    assert_eq!(
        rw.fresh, 0,
        "fresh_var() must not run before temporary branch admission succeeds"
    );
    drop(rw);
    drop(budget);
    assert_eq!(pool.granted(), 0);
}

fn subclass_tbox() -> Tbox {
    tbox(&format!(
        "@prefix ex: <{EX}> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
         ex:B rdfs:subClassOf ex:A ."
    ))
}

#[test]
fn rewrite_releases_credit_on_cancellation_and_unwind() {
    struct Interrupted;

    let t = subclass_tbox();
    let query = parse(&format!("PREFIX ex: <{EX}> SELECT ?s {{ ?s a ex:A }}"));
    let pool = sparkles_core::sparql::pool::QueryPool::new(1 << 20);
    for unwind in [false, true] {
        let stop = || {
            if pool.granted() == 0 {
                return Ok(());
            }
            if unwind {
                std::panic::panic_any(Interrupted);
            }
            Err(sparkles_core::Error::Cancelled)
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rewrite_query_guarded_with_parent(
                &query,
                &[],
                &t,
                DEFAULT_MAX_UNION,
                None,
                Some(pool.work_parent()),
                &stop,
            )
        }));
        match outcome {
            Err(panic) if unwind => assert!(panic.is::<Interrupted>()),
            Ok(Err(sparkles_core::Error::Cancelled)) if !unwind => {}
            _ => panic!("expected interruption after the rewriter reserved credit"),
        }
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn temporary_group_backing_capacity_is_admitted() {
    let t = subclass_tbox();
    let query = parse(&format!("PREFIX ex: <{EX}> SELECT ?s {{ ?s a ex:A }}"));
    // Both branches land in the same group. The old per-branch estimate fits this pool,
    // but the outer vector and the spare capacity in the inner vector do not.
    let pool = sparkles_core::sparql::pool::QueryPool::new(1320);
    let budget = crate::budget::Budget::with_parent(Some(4096), Some(pool.work_parent()));
    let result = rewrite_query_in_budget(&query, &[], &t, DEFAULT_MAX_UNION, &budget, &|| Ok(()));
    assert!(
        matches!(
            result,
            Err(sparkles_core::Error::BudgetExceeded(
                sparkles_core::Budget {
                    kind: sparkles_core::BudgetKind::ServerMemory,
                    ..
                }
            ))
        ),
        "expected ServerMemory refusal, charged peak was {}",
        budget.peak()
    );
    assert_eq!(budget.used(), 0);
    drop(budget);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn projection_names_move_into_emitted_credit() {
    let t = subclass_tbox();
    let name = "v".repeat(64 * 1024);
    let query = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?{name} {{ ?{name} a ex:A }}"
    ));
    // One shared projection name, two temporary patterns, and two emitted patterns fit.
    // Charging the shared name a second time while those patterns overlap does not fit.
    // The original algebra estimate and the name table also overlap the branches.
    let cap = 8 * name.len() + 24 * 1024;
    let pool = sparkles_core::sparql::pool::QueryPool::new(cap as u64);
    let budget = crate::budget::Budget::with_parent(Some(cap * 2), Some(pool.work_parent()));
    let rewritten =
        rewrite_query_in_budget(&query, &[], &t, DEFAULT_MAX_UNION, &budget, &|| Ok(()))
            .unwrap()
            .unwrap();
    assert!(budget.used() >= 3 * name.len());
    let payload = rewritten.into_rewritten();
    assert_eq!(branches(&payload), vec![2]);
    assert_eq!(budget.used(), 0);
    drop(budget);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn values_only_rewrite_reserves_unchanged_algebra() {
    let query = parse(r#"SELECT ?x WHERE { VALUES ?x { "one" "two" "three" } }"#);
    let pool = sparkles_core::sparql::pool::QueryPool::new(1 << 20);
    let sibling = pool.work_parent().reserve(pool.capacity()).unwrap();
    let tbox = Tbox::default();
    let rewrite = || {
        rewrite_query_guarded_with_parent(
            &query,
            &[],
            &tbox,
            DEFAULT_MAX_UNION,
            None,
            Some(pool.work_parent()),
            &|| Ok(()),
        )
    };
    let error = rewrite().expect_err("VALUES clone needs memory");
    assert!(matches!(error, sparkles_core::Error::BudgetExceeded(b)
        if b.kind == sparkles_core::BudgetKind::ServerMemory));
    assert_eq!(pool.granted(), sibling.bytes());
    drop(sibling);
    let result = rewrite().unwrap().unwrap();
    assert!(pool.granted() > 0);
    drop(result);
    assert_eq!(pool.granted(), 0);
}

// ------------------------------------------------ pre-expansion VALUES factoring tests

fn test_store(ttl: &str) -> sparkles_core::store::Store {
    let head = format!(
        "@prefix ex: <{EX}> .\n\
         @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n"
    );
    let s = sparkles_core::store::Store::in_memory(sparkles_core::store::StoreOptions::default());
    s.load(&[sparkles_core::io::Source::from_bytes(
        format!("{head}{ttl}").into_bytes(),
        sparkles_core::io::RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn ql_opts(max_union: usize) -> sparkles_core::sparql::QueryOptions {
    let r = crate::query::QueryReasoner::new(
        crate::Profile::OwlQl,
        &crate::Extras::default(),
        crate::Inputs::default(),
    )
    .unwrap()
    .with_max_union(max_union);
    sparkles_core::sparql::QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        no_cache: true,
        reasoning: Some(r.provider()),
        ..Default::default()
    }
}

fn run_sparql(
    s: &sparkles_core::store::Store,
    q: &str,
    opts: &sparkles_core::sparql::QueryOptions,
) -> sparkles_core::sparql::QueryResult {
    sparkles_core::sparql::query(s.snapshot(), q, opts).unwrap_or_else(|e| panic!("{q}: {e}"))
}

/// Sorted bag of result rows (preserving multiplicities).
fn sorted_rows(r: &sparkles_core::sparql::QueryResult) -> Vec<String> {
    let mut v: Vec<String> = r
        .rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|t| t.as_ref().map_or("UNDEF".into(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    v.sort();
    v
}

/// Execute `q` under flat (unfactored) OWL 2 QL PerfectRef for exact differential parity.
fn run_flat_ql(
    s: &sparkles_core::store::Store,
    q: &str,
    max_union: usize,
    initial_bindings: Vec<(String, Term)>,
) -> sparkles_core::sparql::QueryResult {
    let mut opts = ql_opts(max_union);
    opts.initial_bindings = initial_bindings;
    run_flat_ql_with_opts(s, q, &opts)
}

fn run_flat_ql_with_opts(
    s: &sparkles_core::store::Store,
    q: &str,
    opts: &sparkles_core::sparql::QueryOptions,
) -> sparkles_core::sparql::QueryResult {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            DISABLE_FACTORING.set(self.0);
        }
    }
    let _reset = Reset(DISABLE_FACTORING.replace(true));
    run_sparql(s, q, opts)
}

/// Execute `q` against a full OWL 2 RL materialization of `ttl` (for non-anonymous queries).
fn materialized_bag(ttl: &str, q: &str) -> Vec<String> {
    let s = test_store(ttl);
    crate::materialize(&s, &crate::Profile::OwlRl, &crate::ReasonOptions::default()).unwrap();
    let opts = sparkles_core::sparql::QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        default_graph_extra: vec![crate::INFERRED_GRAPH.into()],
        ..Default::default()
    };
    sorted_rows(&run_sparql(&s, q, &opts))
}

/// Build a 3-level property tree rooted at `root`: `root` <- `l1_i` <- `l2_i_j` <- `l3_i_j_k`.
fn deep_prop_tree(root: &str, fan1: usize, fan2: usize, fan3: usize) -> String {
    let mut ttl = format!("ex:{root} a owl:ObjectProperty .\n");
    for i in 0..fan1 {
        let l1 = format!("{root}_l1_{i}");
        ttl.push_str(&format!(
            "ex:{l1} a owl:ObjectProperty ; rdfs:subPropertyOf ex:{root} .\n"
        ));
        for j in 0..fan2 {
            let l2 = format!("{root}_l2_{i}_{j}");
            ttl.push_str(&format!(
                "ex:{l2} a owl:ObjectProperty ; rdfs:subPropertyOf ex:{l1} .\n"
            ));
            for k in 0..fan3 {
                let l3 = format!("{root}_l3_{i}_{j}_{k}");
                ttl.push_str(&format!(
                    "ex:{l3} a owl:ObjectProperty ; rdfs:subPropertyOf ex:{l2} .\n"
                ));
            }
        }
    }
    ttl
}

/// Build a 3-level class tree rooted at `root`: `root` <- `l1_i` <- `l2_i_j` <- `l3_i_j_k`.
fn deep_class_tree(root: &str, fan1: usize, fan2: usize, fan3: usize) -> String {
    let mut ttl = format!("ex:{root} a owl:Class .\n");
    for i in 0..fan1 {
        let l1 = format!("{root}_l1_{i}");
        ttl.push_str(&format!(
            "ex:{l1} a owl:Class ; rdfs:subClassOf ex:{root} .\n"
        ));
        for j in 0..fan2 {
            let l2 = format!("{root}_l2_{i}_{j}");
            ttl.push_str(&format!(
                "ex:{l2} a owl:Class ; rdfs:subClassOf ex:{l1} .\n"
            ));
            for k in 0..fan3 {
                let l3 = format!("{root}_l3_{i}_{j}_{k}");
                ttl.push_str(&format!(
                    "ex:{l3} a owl:Class ; rdfs:subClassOf ex:{l2} .\n"
                ));
            }
        }
    }
    ttl
}

#[test]
fn values_factoring_deep_multi_level_property_hierarchy_avoids_max_union_and_matches_oracle() {
    // Each root has 1 + 3 + 6 + 12 = 22 named properties -> flat product = 22^3 = 10,648 >> 32.
    let mut ttl = String::new();
    ttl.push_str(&deep_prop_tree("p", 3, 2, 2));
    ttl.push_str(&deep_prop_tree("q", 3, 2, 2));
    ttl.push_str(&deep_prop_tree("r", 3, 2, 2));
    ttl.push_str(
        "ex:a ex:p_l3_0_1_1 ex:b . ex:b ex:q_l2_2_0 ex:c . ex:c ex:r_l3_1_0_1 ex:d .\n\
         ex:a ex:p_l1_1 ex:b . ex:b ex:q_l3_0_0_0 ex:c2 . ex:c2 ex:r ex:d2 .\n\
         ex:x ex:p_l3_2_1_0 ex:y . ex:y ex:q ex:z . ex:z ex:r_l1_0 ex:w .\n",
    );
    let s = test_store(&ttl);
    let q_full = "SELECT ?x ?w { ?x ex:p ?y . ?y ex:q ?z . ?z ex:r ?w }";
    let q_proj = "SELECT ?x { ?x ex:p ?y . ?y ex:q ?z . ?z ex:r ?w }";

    // Rewriting itself produces 1 factored branch with VALUES tables well under max_union = 32.
    let t = tbox(&format!(
        "@prefix ex: <{EX}> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . {ttl}"
    ));
    let rw = rewrite_query(
        &parse(&format!("PREFIX ex: <{EX}> {q_full}")),
        &[],
        &t,
        32,
        None,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(branches(&rw), vec![1]);
    assert!(rw.derive.is_empty());
    assert!(
        rw.query.to_sse().contains("(table "),
        "{}",
        rw.query.to_sse()
    );

    // End-to-end parity against OWL 2 RL materialization AND derivation fallback.
    for q in [q_full, q_proj] {
        let got = run_sparql(&s, q, &ql_opts(32));
        assert_eq!(
            got.reasoning().unwrap().report.tables,
            0,
            "{q}: must not derive"
        );
        assert!(
            !got.plan()
                .warnings
                .iter()
                .any(|w| w.message.contains("budget.maxUnion")),
            "{q}: {:?}",
            got.plan().warnings
        );
        // Flat with max_union=32 trips into OWL 2 RL demand fallback; compare directly.
        let fallback = run_flat_ql(&s, q, 32, vec![]);
        assert!(fallback.reasoning().unwrap().report.tables > 0);
        assert_eq!(sorted_rows(&got), sorted_rows(&fallback), "{q} vs fallback");
        assert_eq!(
            sorted_rows(&got),
            materialized_bag(&ttl, q),
            "{q} vs materialized"
        );
    }
}

#[test]
fn values_factoring_deep_multi_level_class_hierarchy_avoids_max_union_and_matches_oracle() {
    // Each root has 22 named classes -> flat product = 22^3 = 10,648 >> 32.
    let mut ttl = String::new();
    ttl.push_str(&deep_class_tree("A", 3, 2, 2));
    ttl.push_str(&deep_class_tree("B", 3, 2, 2));
    ttl.push_str(&deep_class_tree("C", 3, 2, 2));
    ttl.push_str(
        "ex:e1 a ex:A_l3_0_1_0 , ex:A_l1_2 . ex:e2 a ex:B_l2_1_1 . ex:e3 a ex:C_l3_2_0_1 .\n\
         ex:e1 a ex:B_l3_0_0_1 .\n",
    );
    let s = test_store(&ttl);
    // Multi-atom deep class hierarchy AND single-atom deep class hierarchy past max_union = 10.
    for (q, max_u) in [
        ("SELECT ?x ?y ?z { ?x a ex:A . ?y a ex:B . ?z a ex:C }", 32),
        ("SELECT ?x { ?x a ex:A . ?x a ex:B }", 32),
        ("SELECT ?x { ?x a ex:A }", 10),
    ] {
        let got = run_sparql(&s, q, &ql_opts(max_u));
        assert_eq!(
            got.reasoning().unwrap().report.tables,
            0,
            "{q}: must not derive"
        );
        let fallback = run_flat_ql(&s, q, max_u, vec![]);
        assert!(
            fallback.reasoning().unwrap().report.tables > 0,
            "{q}: flat should fall back"
        );
        assert_eq!(sorted_rows(&got), sorted_rows(&fallback), "{q} vs fallback");
        assert_eq!(
            sorted_rows(&got),
            materialized_bag(&ttl, q),
            "{q} vs materialized"
        );
    }
}

#[test]
fn values_factoring_inverse_and_symmetric_role_hierarchies_match_flat_and_materialized() {
    let mut ttl = String::new();
    // Forward + inverse trees under ex:p (5 fwd + 5 inv = 10) and ex:q (5 fwd + 5 inv = 10).
    // Flat product = 10 * 10 = 100 > FLAT_MULTI_ATOM_LIMIT (16) and > max_union (32).
    ttl.push_str(&deep_prop_tree("p", 2, 1, 1));
    ttl.push_str(&deep_prop_tree("invP", 2, 1, 1));
    ttl.push_str("ex:invP owl:inverseOf ex:p .\n");
    ttl.push_str(&deep_prop_tree("q", 2, 1, 1));
    ttl.push_str(&deep_prop_tree("invQ", 2, 1, 1));
    ttl.push_str("ex:invQ owl:inverseOf ex:q .\n");
    ttl.push_str(&deep_prop_tree("sym", 2, 2, 0));
    ttl.push_str("ex:sym a owl:SymmetricProperty .\n");
    ttl.push_str(
        "ex:a ex:p_l3_0_0_0 ex:b . ex:c ex:invP_l2_1_0 ex:a .\n\
         ex:b ex:q_l1_0 ex:d . ex:e ex:invQ_l3_0_0_0 ex:c .\n\
         ex:u ex:sym_l2_0_1 ex:v . ex:w ex:sym_l1_1 ex:v . ex:u ex:sym_l1_0 ex:u .\n",
    );
    let s = test_store(&ttl);
    for q in [
        "SELECT ?x ?z { ?x ex:p ?y . ?y ex:q ?z }",
        "SELECT ?x ?y ?z { ?x ex:p ?y . ?y ex:q ?z }",
        "SELECT ?x ?z { ?x ex:sym ?y . ?y ex:sym ?z }",
        "SELECT ?x { ?x ex:sym ?x . ?x ex:sym ?y }",
    ] {
        let factored = run_sparql(&s, q, &ql_opts(32));
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        let flat = run_flat_ql(&s, q, 4_096, vec![]);
        assert_eq!(flat.reasoning().unwrap().report.tables, 0, "{q}");
        assert_eq!(sorted_rows(&factored), sorted_rows(&flat), "{q} vs flat");
        assert_eq!(
            sorted_rows(&factored),
            materialized_bag(&ttl, q),
            "{q} vs materialized"
        );
    }
}

#[test]
fn values_factoring_anonymous_existential_witnesses_and_not_exists_suppression_match_flat() {
    let mut ttl = String::new();
    // 7 properties under ex:p, 7 classes under ex:AcademicUnit -> flat >= 49 > 16.
    ttl.push_str(&deep_prop_tree("p", 2, 1, 1));
    ttl.push_str(&deep_class_tree("AcademicUnit", 2, 1, 1));
    ttl.push_str(&deep_class_tree("Prof", 2, 1, 0));
    ttl.push_str(
        "ex:Chair a owl:Class ; rdfs:subClassOf ex:Prof_l1_0 .\n\
         ex:Prof rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p_l3_0_0_0 ; \
             owl:someValuesFrom owl:Thing ] .\n\
         ex:Chair rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p_l2_1_0 ; \
             owl:someValuesFrom ex:AcademicUnit_l2_0_0 ] .\n\
         ex:ann a ex:Prof_l2_1_0 .\n\
         ex:bob a ex:Chair .\n\
         ex:carol a ex:Chair ; ex:p_l3_1_0_0 ex:c1 , ex:c2 .\n\
         ex:c1 a ex:AcademicUnit_l3_0_0_0 . ex:c2 a ex:AcademicUnit_l1_1 .\n\
         ex:dave a ex:Prof ; ex:p_l1_0 ex:d1 .\n",
    );
    let s = test_store(&ttl);
    // ASK queries (anonymous witness must succeed where OWL 2 RL alone fails).
    for q in [
        "ASK { ex:ann ex:p ?c }",
        "ASK { ex:bob ex:p ?c . ?c a ex:AcademicUnit }",
        "ASK { ex:ann ex:p ?c . ?c a ex:AcademicUnit }",
    ] {
        let factored = run_sparql(&s, q, &ql_opts(32));
        let flat = run_flat_ql(&s, q, 4_096, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        assert_eq!(factored.boolean, flat.boolean, "{q}");
    }
    assert!(
        run_sparql(
            &s,
            "ASK { ex:bob ex:p ?c . ?c a ex:AcademicUnit }",
            &ql_opts(32)
        )
        .boolean
    );
    assert!(
        !run_sparql(
            &s,
            "ASK { ex:ann ex:p ?c . ?c a ex:AcademicUnit }",
            &ql_opts(32)
        )
        .boolean
    );

    // SELECT queries verifying projected multiplicities and NOT EXISTS suppression of unnamed rows.
    for q in [
        "SELECT ?x { ?x ex:p ?c . ?c a ex:AcademicUnit }",
        "SELECT ?x ?c { ?x ex:p ?c . ?c a ex:AcademicUnit }",
        "SELECT ?c { ex:bob ex:p ?c . ?c a ex:AcademicUnit }",
        "SELECT ?x { ?x ex:p ?c . ?x a ex:Prof }",
    ] {
        let factored = run_sparql(&s, q, &ql_opts(32));
        let flat = run_flat_ql(&s, q, 4_096, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        assert_eq!(sorted_rows(&factored), sorted_rows(&flat), "{q} vs flat");
    }
    // Verify carol appears twice (for c1 and c2, NOT a third unnamed row) and bob appears once.
    let res = sorted_rows(&run_sparql(
        &s,
        "SELECT ?x { ?x ex:p ?c . ?c a ex:AcademicUnit }",
        &ql_opts(32),
    ));
    assert_eq!(
        res,
        vec![
            format!("<{EX}bob>"),
            format!("<{EX}carol>"),
            format!("<{EX}carol>"),
        ]
    );
}

#[test]
fn values_factoring_shared_witness_joins_and_equalities_match_flat() {
    let mut ttl = String::new();
    // 7 properties under ex:p, 7 under ex:q -> flat >= 49 > 16, forcing pre-expansion factoring.
    ttl.push_str(&deep_prop_tree("p", 2, 1, 1));
    ttl.push_str(&deep_prop_tree("q", 2, 1, 1));
    ttl.push_str(&deep_class_tree("A", 2, 1, 1));
    ttl.push_str(&deep_class_tree("B", 2, 1, 1));
    ttl.push_str(
        // (a) Diamond subproperty `ex:s ⊑ p_l2_0_0 ⊑ p` and `ex:s ⊑ q_l2_1_0 ⊑ q` with `ex:W ⊑ ∃ex:s`.
        "ex:s a owl:ObjectProperty ; rdfs:subPropertyOf ex:p_l2_0_0 , ex:q_l2_1_0 .\n\
         ex:W a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:s ; \
             owl:someValuesFrom owl:Thing ] .\n\
         // (b) Mixed forward/inverse shared witness: `ex:m ⊑ p_l1_1`, `ex:m⁻ ⊑ q_l1_0`, `ex:WM ⊑ ∃ex:m`.\n\
         ex:m a owl:ObjectProperty ; rdfs:subPropertyOf ex:p_l1_1 .\n\
         ex:mInv a owl:ObjectProperty ; owl:inverseOf ex:m ; rdfs:subPropertyOf ex:q_l1_0 .\n\
         ex:WM a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:m ; \
             owl:someValuesFrom owl:Thing ] .\n\
         // (c) Shared class witness via domain + inverse existential: `C ⊑ A_l1_0, B_l1_1`,\n\
         // `ex:w rdfs:domain ex:C`, `ex:D ⊑ ∃ex:w⁻`.\n\
         ex:C a owl:Class ; rdfs:subClassOf ex:A_l1_0 , ex:B_l1_1 .\n\
         ex:w a owl:ObjectProperty ; rdfs:domain ex:C .\n\
         ex:wInv a owl:ObjectProperty ; owl:inverseOf ex:w .\n\
         ex:D a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:wInv ; \
             owl:someValuesFrom owl:Thing ] .\n\
         ex:a a ex:W .\n\
         ex:b a ex:W ; ex:s ex:o1 , ex:o2 .\n\
         ex:mNode a ex:WM .\n\
         ex:dNode a ex:D .\n",
    );
    // Strip `//` comments that are not valid Turtle.
    let ttl: String = ttl
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let s = test_store(&ttl);

    for q in [
        // Diamond shared witness: ex:a gets anonymous row once; ex:b gets 2*2=4 stored rows (suppressed unnamed).
        "SELECT ?x { ?x ex:p ?y . ?x ex:q ?y }",
        // Equality binding (?z = ?x) unlocked by unifying shared witness ?y.
        "SELECT ?x ?z { ?x ex:p ?y . ?z ex:q ?y }",
        // Constant unification (?x = ex:a) unlocked by unifying shared witness ?y.
        "SELECT ?x { ex:a ex:p ?y . ?x ex:q ?y }",
        // Mixed forward + inverse shared witness: ex:mNode matches via ex:m(mNode, u) & ex:mInv(u, mNode).
        "SELECT ?x { ?x ex:p ?y . ?y ex:q ?x }",
    ] {
        let factored = run_sparql(&s, q, &ql_opts(64));
        let flat = run_flat_ql(&s, q, 8_192, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        assert_eq!(sorted_rows(&factored), sorted_rows(&flat), "{q} vs flat");
    }

    // Verify anonymous witnesses were genuinely produced (not empty).
    let diamond = sorted_rows(&run_sparql(
        &s,
        "SELECT ?x { ?x ex:p ?y . ?x ex:q ?y }",
        &ql_opts(64),
    ));
    assert!(diamond.contains(&format!("<{EX}a>")), "{diamond:?}");
    let mixed = sorted_rows(&run_sparql(
        &s,
        "SELECT ?x { ?x ex:p ?y . ?y ex:q ?x }",
        &ql_opts(64),
    ));
    assert!(mixed.contains(&format!("<{EX}mNode>")), "{mixed:?}");

    // Shared class witness via domain + inverse existential.
    let ask_q = "ASK { ?x a ex:A . ?x a ex:B }";
    let factored_ask = run_sparql(&s, ask_q, &ql_opts(64));
    let flat_ask = run_flat_ql(&s, ask_q, 8_192, vec![]);
    assert!(factored_ask.boolean);
    assert_eq!(factored_ask.boolean, flat_ask.boolean);

    // Initial bindings respected during shared-witness unification.
    for val in ["a", "other"] {
        let binding = vec![(
            "x".into(),
            Term::NamedNode(NamedNode::new_unchecked(format!("{EX}{val}"))),
        )];
        let mut opts = ql_opts(64);
        opts.initial_bindings = binding.clone();
        let q = "SELECT ?x { ex:a ex:p ?y . ?x ex:q ?y }";
        let factored = run_sparql(&s, q, &opts);
        let flat = run_flat_ql(&s, q, 8_192, binding);
        assert_eq!(sorted_rows(&factored), sorted_rows(&flat), "{val}");
    }
}

#[test]
fn values_factoring_projected_bag_multiplicities_and_blank_nodes_match_flat_and_materialized() {
    let mut ttl = String::new();
    ttl.push_str(&deep_prop_tree("p", 2, 1, 1));
    ttl.push_str(&deep_prop_tree("q", 2, 1, 1));
    ttl.push_str(&deep_class_tree("A", 2, 1, 1));
    // Overlapping subproperty & subclass assertions for the SAME pair (a, b) and (b, d) MUST
    // deduplicate to 1, while distinct witness (a, c) -> (c, e) keeps multiplicity 2!
    ttl.push_str(
        "ex:a a ex:A , ex:A_l1_0 , ex:A_l3_0_0_0 .\n\
         ex:a ex:p ex:b ; ex:p_l1_0 ex:b ; ex:p_l3_0_0_0 ex:b ; ex:p_l2_1_0 ex:c .\n\
         ex:b ex:q ex:d ; ex:q_l1_0 ex:d ; ex:q_l3_1_0_0 ex:d .\n\
         ex:c ex:q_l2_0_0 ex:e ; ex:q_l1_1 ex:e .\n",
    );
    let s = test_store(&ttl);
    for q in [
        "SELECT ?x { ?x ex:p ?y . ?y ex:q ?z }",
        "SELECT ?x { ?x ex:p _:b . _:b ex:q ?z }",
        "SELECT (COUNT(*) AS ?n) { ?x ex:p ?y . ?y ex:q ?z }",
        "SELECT (COUNT(?x) AS ?n) { ?x ex:p ?y . ?y ex:q ?z }",
        "SELECT ?x { ?x a ex:A . ?x ex:p ?y }",
        "SELECT (COUNT(*) AS ?n) { ?x a ex:A . ?x ex:p ?y }",
        "SELECT (1 AS ?k) { ex:a ex:p ex:b . ex:b ex:q ex:d }",
    ] {
        let factored = run_sparql(&s, q, &ql_opts(32));
        let flat = run_flat_ql(&s, q, 4_096, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        assert_eq!(sorted_rows(&factored), sorted_rows(&flat), "{q} vs flat");
        assert_eq!(
            sorted_rows(&factored),
            materialized_bag(&ttl, q),
            "{q} vs materialized"
        );
    }
    // Explicitly assert exact bag count = 2 (NOT 3*3 + 1*2 = 11 from unprojected VALUES vars!).
    let bag = sorted_rows(&run_sparql(
        &s,
        "SELECT ?x { ?x ex:p ?y . ?y ex:q ?z }",
        &ql_opts(32),
    ));
    assert_eq!(bag, vec![format!("<{EX}a>"), format!("<{EX}a>")]);
}

#[test]
fn values_factoring_never_prunes_entailed_class_absent_in_explicit_data() {
    let mut ttl = String::new();
    ttl.push_str(&deep_class_tree("Top", 2, 1, 1));
    ttl.push_str(&deep_prop_tree("p", 2, 1, 1));
    // Zero explicit `rdf:type ex:Mid` or `rdf:type ex:Top` triples exist in the store!
    ttl.push_str(
        "ex:Mid a owl:Class ; rdfs:subClassOf ex:Top_l1_0 .\n\
         ex:p_l2_0_0 rdfs:domain ex:Mid .\n\
         ex:alice ex:p_l3_0_0_0 ex:obj .\n",
    );
    let s = test_store(&ttl);
    for q in [
        "SELECT ?x { ?x a ex:Top . ?x ex:p ?o }",
        "SELECT ?x { ?x a ex:Mid . ?x ex:p ?o }",
    ] {
        let factored = run_sparql(&s, q, &ql_opts(32));
        let flat = run_flat_ql(&s, q, 4_096, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        let got = sorted_rows(&factored);
        assert_eq!(got, vec![format!("<{EX}alice>")], "{q}");
        assert_eq!(got, sorted_rows(&flat), "{q} vs flat");
        assert_eq!(got, materialized_bag(&ttl, q), "{q} vs materialized");
    }
}

#[test]
fn values_factoring_equivalence_cycles_terminate_and_match_flat() {
    let mut ttl = String::new();
    ttl.push_str(&deep_class_tree("A", 2, 1, 1));
    ttl.push_str(&deep_prop_tree("p", 2, 1, 1));
    ttl.push_str(
        "ex:A2 a owl:Class ; owl:equivalentClass ex:A .\n\
         ex:p2 a owl:ObjectProperty ; owl:equivalentProperty ex:p .\n\
         ex:pInv a owl:ObjectProperty ; owl:inverseOf ex:p2 .\n\
         ex:e1 a ex:A2 ; ex:p2 ex:e2 .\n\
         ex:e3 ex:pInv ex:e1 . ex:e3 a ex:A_l3_0_0_0 .\n",
    );
    let s = test_store(&ttl);
    for q in [
        "SELECT ?x ?y { ?x a ex:A . ?x ex:p ?y }",
        "SELECT ?x ?y { ?x a ex:A2 . ?x ex:p2 ?y }",
    ] {
        let factored = run_sparql(&s, q, &ql_opts(32));
        let flat = run_flat_ql(&s, q, 4_096, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        assert_eq!(sorted_rows(&factored), sorted_rows(&flat), "{q} vs flat");
        assert_eq!(
            sorted_rows(&factored),
            materialized_bag(&ttl, q),
            "{q} vs materialized"
        );
    }
}

#[test]
fn values_factoring_charges_buffers_and_releases_credit_on_refusal_cancel_and_unwind() {
    let mut onto = String::from(
        "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
         ex:p a owl:ObjectProperty . ex:q a owl:ObjectProperty . ",
    );
    let pad = "x".repeat(512);
    for i in 0..40 {
        onto.push_str(&format!(
            "ex:p_{i:02}_{pad} a owl:ObjectProperty ; rdfs:subPropertyOf ex:p . \
             ex:q_{i:02}_{pad} a owl:ObjectProperty ; rdfs:subPropertyOf ex:q . "
        ));
    }
    let t = tbox(&onto);
    let q = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?x ?z {{ ?x ex:p ?y . ?y ex:q ?z }}"
    ));

    // 1. Ample pool: factored rewrite succeeds in 1 branch, retains emitted VALUES credit,
    //    and releases every byte when dropped.
    let ample = sparkles_core::sparql::pool::QueryPool::new(4 << 20);
    let guarded = rewrite_query_guarded_with_parent(
        &q,
        &[],
        &t,
        32,
        None,
        Some(ample.work_parent()),
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(branches(&guarded.rewritten), vec![1]);
    assert!(guarded.rewritten.query.to_sse().contains("(table "));
    // Two 41-entry VALUES tables of ~530-byte IRIs must hold > 40 KiB of emitted credit.
    assert!(
        ample.granted() > 40 * 1024,
        "emitted VALUES tables must stay charged: {}",
        ample.granted()
    );
    drop(guarded);
    assert_eq!(ample.granted(), 0);

    // 2. Tight pool refuses factored VALUES allocation and returns all credit.
    let tight = sparkles_core::sparql::pool::QueryPool::new(16 * 1024);
    let err = rewrite_query_guarded_with_parent(
        &q,
        &[],
        &t,
        32,
        None,
        Some(tight.work_parent()),
        &|| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
                kind: sparkles_core::BudgetKind::ServerMemory,
                ..
            })
        ),
        "expected ServerMemory refusal, got {err:?}"
    );
    assert_eq!(tight.granted(), 0);

    // 3. Cancellation and unwind mid-expansion (after the preflight polls have passed)
    //    release all credit.
    struct Interrupted;
    let pool = sparkles_core::sparql::pool::QueryPool::new(4 << 20);
    for unwind in [false, true] {
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let stop = || {
            let n = polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // Allow initial syntax check and preflight polls to pass, then interrupt
            // inside `factored::partition_factors`, which expands each atom's closure.
            if n < 3 {
                return Ok(());
            }
            if unwind {
                std::panic::panic_any(Interrupted);
            }
            Err(sparkles_core::Error::Cancelled)
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rewrite_query_guarded_with_parent(
                &q,
                &[],
                &t,
                32,
                None,
                Some(pool.work_parent()),
                &stop,
            )
        }));
        match outcome {
            Err(panic) if unwind => assert!(panic.is::<Interrupted>()),
            Ok(Err(sparkles_core::Error::Cancelled)) if !unwind => {}
            _ => panic!("expected interruption during factored expansion"),
        }
        assert!(
            polls.load(std::sync::atomic::Ordering::Relaxed) >= 4,
            "stop must be reached during factored expansion"
        );
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn exists_closure_streams_duplicate_heavy_seeds_with_pre_allocation_admission() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Build N = 200 subproperties sharing the SAME M = 20 predecessor classes:
    // 4,000 raw seed occurrences, only 20 distinct seeds.
    let mut onto = String::from(
        "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . ex:p a owl:ObjectProperty . ",
    );
    for m in 0..20 {
        onto.push_str(&format!("ex:C{m} a owl:Class . "));
    }
    for n in 0..200 {
        onto.push_str(&format!(
            "ex:s{n} a owl:ObjectProperty ; rdfs:subPropertyOf ex:p . "
        ));
        for m in 0..20 {
            onto.push_str(&format!(
                "ex:C{m} rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:s{n} ; \
                 owl:someValuesFrom owl:Thing ] . "
            ));
        }
    }
    let t = tbox(&onto);
    let p_sym = t.lookup(&format!("{EX}p")).unwrap();
    let base = t.names.len() as u32;

    // 1. Streaming deduplication avoids materializing a 4,000-element seed Vec:
    //    `RoleClosure` (~201 roles) + 20 distinct seeds fit easily in 24 KiB, well under
    //    the ~48 KiB a raw 4,000-element seed buffer alone would demand alongside closures.
    let pool = sparkles_core::sparql::pool::QueryPool::new(24 * 1024);
    let budget = crate::budget::Budget::with_parent(Some(64 * 1024), Some(pool.work_parent()));
    let mut held = crate::budget::Held::new(&budget);
    let mut hier = Hierarchy::new(&t, base, &|| Ok(()), &mut held).unwrap();
    let ec = hier
        .exists_closure(
            Role {
                p: p_sym,
                inv: false,
            },
            &|| Ok(()),
            &mut held,
        )
        .unwrap();
    assert_eq!(ec.classes.len(), 20);
    drop(hier);
    drop(held);
    assert_eq!(budget.used(), 0);
    drop(budget);
    assert_eq!(pool.granted(), 0);

    // 2. Initial hash-table allocation admission (exact hashbrown sizing):
    //    `reserve(8)` for 8-byte `Basic`/`Role` allocates 16 buckets (14 usable = 160 B).
    //    A 144-byte tight budget MUST refuse BEFORE calling `reserve(8)` so `set.capacity() == 0`.
    let c_syms: Vec<Basic> = (0..16)
        .map(|m| Basic::Class(t.lookup(&format!("{EX}C{m}")).unwrap()))
        .collect();
    {
        let tight144 = sparkles_core::sparql::pool::QueryPool::new(144);
        let b144 = crate::budget::Budget::with_parent(Some(4096), Some(tight144.work_parent()));
        let mut h144 = crate::budget::Held::new(&b144);
        let mut set: FxHashSet<Basic> = FxHashSet::default();
        let mut charged = 0usize;
        let err = admit_hashset_insert(&mut set, c_syms[0], &mut h144, &mut charged).unwrap_err();
        assert!(
            matches!(
                err,
                sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
                    kind: sparkles_core::BudgetKind::ServerMemory,
                    ..
                })
            ),
            "expected ServerMemory refusal under 144 B cap, got {err:?}"
        );
        assert_eq!(
            set.capacity(),
            0,
            "hashbrown reserve(8) must not allocate before admission succeeds"
        );
        assert_eq!(charged, 0);
        drop(h144);
        drop(b144);
        assert_eq!(tight144.granted(), 0);
    }

    // 3. Duplicate-heavy streaming admission: stream 100 duplicate copies each of 16 distinct
    //    classes into `expand_basics_iter` under a 380 B parent pool that admits the initial
    //    14-usable table (160 B) + 16-elem queue (128 B) = 288 B, deduplicates all 1,400
    //    copies of C0..C13 with zero growth, and refuses growth on C14 (160 + 304 = 464 B > 380 B)
    //    BEFORE pulling C15 or allocating the grown table.
    let pulled = AtomicUsize::new(0);
    let stream = c_syms.iter().flat_map(|&b| {
        std::iter::repeat_n(b, 100).inspect(|_| {
            pulled.fetch_add(1, Ordering::Relaxed);
        })
    });
    let tight_pool = sparkles_core::sparql::pool::QueryPool::new(380);
    let tight_budget =
        crate::budget::Budget::with_parent(Some(4096), Some(tight_pool.work_parent()));
    let mut tight_held = crate::budget::Held::new(&tight_budget);
    let err = expand_basics_iter(&t, stream, &|| Ok(()), &mut tight_held).unwrap_err();
    assert!(
        matches!(
            err,
            sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
                kind: sparkles_core::BudgetKind::ServerMemory,
                ..
            })
        ),
        "expected ServerMemory refusal, got {err:?}"
    );
    let n_pulled = pulled.load(Ordering::Relaxed);
    assert!(
        n_pulled < 1600,
        "admission must fail before consuming/allocating remaining distinct seeds: pulled {n_pulled}"
    );
    drop(tight_held);
    drop(tight_budget);
    assert_eq!(tight_pool.granted(), 0);
}

#[test]
fn values_factoring_preflight_detects_domain_range_role_hierarchies_under_high_max_union() {
    // `?x a ex:A . ?y a ex:B` where A and B have NO subclasses, only domain/range properties
    // each with 31 named subproperties -> flat product is 33 * 33 = 1,089 <= max_union (4096).
    // Preflight must still factor immediately into 4 compact branches instead of 1,089 UNIONs.
    let mut ttl = String::from(
        "ex:A a owl:Class . ex:B a owl:Class .\n\
         ex:p a owl:ObjectProperty ; rdfs:domain ex:A .\n\
         ex:q a owl:ObjectProperty ; rdfs:range ex:B .\n",
    );
    for i in 0..31 {
        ttl.push_str(&format!(
            "ex:p{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:p .\n\
             ex:q{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:q .\n"
        ));
    }
    ttl.push_str(
        "ex:x1 ex:p17 ex:o1 . ex:x2 a ex:A .\n\
         ex:s1 ex:q23 ex:y1 . ex:y2 a ex:B .\n",
    );
    let q = "SELECT ?x ?y { ?x a ex:A . ?y a ex:B }";
    let t = tbox(&format!(
        "@prefix ex: <{EX}> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . {ttl}"
    ));
    let rw = rewrite_query(
        &parse(&format!("PREFIX ex: <{EX}> {q}")),
        &[],
        &t,
        4_096,
        None,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    // 4 compact branches: (A, B), (A, q*), (p*, B), (p*, q*) — NOT 33*33 = 1089.
    assert_eq!(branches(&rw), vec![4]);
    assert!(rw.derive.is_empty());
    assert!(
        rw.query.to_sse().contains("(table "),
        "{}",
        rw.query.to_sse()
    );

    // Exact execution parity against flat PerfectRef (max_union=4096) and OWL 2 RL materialization.
    let s = test_store(&ttl);
    let factored = run_sparql(&s, q, &ql_opts(4_096));
    let flat = run_flat_ql(&s, q, 4_096, vec![]);
    assert_eq!(factored.reasoning().unwrap().report.tables, 0);
    assert_eq!(flat.reasoning().unwrap().report.tables, 0);
    assert_eq!(sorted_rows(&factored), sorted_rows(&flat));
    assert_eq!(sorted_rows(&factored), materialized_bag(&ttl, q));
    assert_eq!(sorted_rows(&factored).len(), 4);
}

#[test]
fn values_factoring_disjoint_witness_merge_polls_stop_boundedly() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 300 witness subproperties under ex:p and 300 DISJOINT witness subproperties under ex:q.
    // Warm the hierarchy first so `factored_perfect_ref_charged` executes ONLY the disjoint
    // sorted merge-join (no closure expansion, no unbound variables, no implied atoms).
    let mut onto = String::from(
        "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . \
         ex:p a owl:ObjectProperty . ex:q a owl:ObjectProperty . ",
    );
    for i in 0..300 {
        onto.push_str(&format!(
            "ex:wp{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:p . \
             ex:Cp{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; \
                 owl:onProperty ex:wp{i} ; owl:someValuesFrom owl:Thing ] . \
             ex:wq{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:q . \
             ex:Cq{i} a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; \
                 owl:onProperty ex:wq{i} ; owl:someValuesFrom owl:Thing ] . "
        ));
    }
    let t = tbox(&onto);
    let p_sym = t.lookup(&format!("{EX}p")).unwrap();
    let q_sym = t.lookup(&format!("{EX}q")).unwrap();
    let base = t.names.len() as u32;
    let bgp = Bgp {
        extensions: None,
        calls: Vec::new(),
        stored_vars: 3,
        tbox: &t,
        vars: vec![
            (TermPattern::Variable(Variable::new_unchecked("x")), true),
            (TermPattern::Variable(Variable::new_unchecked("y")), false),
            (TermPattern::Variable(Variable::new_unchecked("z")), true),
        ],
        consts: Vec::new(),
        values: FxHashMap::default(),
    };
    let fq0 = FCq {
        atoms: vec![
            FAtom::R(p_sym, T::Var(0), T::Var(1)),
            FAtom::R(q_sym, T::Var(1), T::Var(2)),
        ],
        binds: Vec::new(),
    };

    // Warm closures with a no-op stop function so every poll counted below comes strictly
    // from `factored_perfect_ref_charged` (1 at next==0 + polls inside the 300+300 merge).
    let pool = sparkles_core::sparql::pool::QueryPool::new(16 << 20);
    let budget = crate::budget::Budget::with_parent(Some(16 << 20), Some(pool.work_parent()));
    let mut hier_held = crate::budget::Held::new(&budget);
    let mut hier = Hierarchy::new(&t, base, &|| Ok(()), &mut hier_held).unwrap();
    hier.role_closure(p_sym, &|| Ok(()), &mut hier_held)
        .unwrap();
    hier.role_closure(q_sym, &|| Ok(()), &mut hier_held)
        .unwrap();

    let merge_polls = AtomicUsize::new(0);
    let mut ref_held = crate::budget::Held::new(&budget);
    let out = bgp
        .factored_perfect_ref_charged(
            fq0.clone(),
            128,
            &mut hier,
            &mut hier_held,
            &|| {
                merge_polls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            &budget,
            &mut ref_held,
        )
        .unwrap()
        .unwrap();
    assert_eq!(out.len(), 1);
    drop(out);
    drop(ref_held);
    // 1 poll at `next == 0`, plus at least 1 poll during the 300+-step disjoint merge
    // (at step 256). Removing merge polling drops this to 1 and fails this assertion.
    let polls = merge_polls.load(Ordering::Relaxed);
    assert!(
        polls >= 2,
        "expected >= 2 stop polls during warmed disjoint witness merge, got {polls}"
    );

    // Cancel strictly inside the merge-join (poll #2) and verify clean cancellation + 0 leak.
    let seen = AtomicUsize::new(0);
    let mut cancel_held = crate::budget::Held::new(&budget);
    let err = bgp
        .factored_perfect_ref_charged(
            fq0,
            128,
            &mut hier,
            &mut hier_held,
            &|| {
                if seen.fetch_add(1, Ordering::Relaxed) >= 1 {
                    return Err(sparkles_core::Error::Cancelled);
                }
                Ok(())
            },
            &budget,
            &mut cancel_held,
        )
        .unwrap_err();
    assert!(matches!(err, sparkles_core::Error::Cancelled), "{err:?}");
    drop(cancel_held);
    drop(hier);
    drop(hier_held);
    assert_eq!(budget.used(), 0);
    drop(budget);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn exists_closure_empty_role_lookups_poll_stop_boundedly() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Wide pure subproperty hierarchy (600 subproperties) with ZERO existential predecessors:
    // outer role lookups in `exists_closure` must still poll `stop` on a bounded cadence.
    let mut onto = String::from(
        "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . ex:p a owl:ObjectProperty . ",
    );
    for i in 0..600 {
        onto.push_str(&format!(
            "ex:sub{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:p . "
        ));
    }
    let t = tbox(&onto);
    let p_sym = t.lookup(&format!("{EX}p")).unwrap();
    let base = t.names.len() as u32;

    let pool = sparkles_core::sparql::pool::QueryPool::new(4 << 20);
    let budget = crate::budget::Budget::with_parent(Some(4 << 20), Some(pool.work_parent()));
    let mut held = crate::budget::Held::new(&budget);
    let mut hier = Hierarchy::new(&t, base, &|| Ok(()), &mut held).unwrap();
    // Warm `role_closure` first so polls come strictly from `exists_closure`'s empty lookup scan.
    hier.role_closure(p_sym, &|| Ok(()), &mut held).unwrap();

    let polls = AtomicUsize::new(0);
    let ec = hier
        .exists_closure(
            Role {
                p: p_sym,
                inv: false,
            },
            &|| {
                polls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            &mut held,
        )
        .unwrap();
    assert!(ec.classes.is_empty());
    assert!(
        polls.load(Ordering::Relaxed) >= 3,
        "expected >= 3 stop polls across 601 empty role lookups, got {}",
        polls.load(Ordering::Relaxed)
    );

    // Now test mid-scan cancellation on the inverse role (not cached yet).
    let seen = AtomicUsize::new(0);
    let err = hier
        .exists_closure(
            Role {
                p: p_sym,
                inv: true,
            },
            &|| {
                if seen.fetch_add(1, Ordering::Relaxed) >= 1 {
                    return Err(sparkles_core::Error::Cancelled);
                }
                Ok(())
            },
            &mut held,
        )
        .err()
        .expect("empty role lookup scan must cancel cleanly");
    assert!(matches!(err, sparkles_core::Error::Cancelled), "{err:?}");
    drop(hier);
    drop(held);
    assert_eq!(budget.used(), 0);
    drop(budget);
    assert_eq!(pool.granted(), 0);
}

/// The callback binds the same object twice for every bound subject.
fn repeated_property(iri: &str, max_union: usize) -> sparkles_core::sparql::QueryOptions {
    use sparkles_core::sparql::extensions::{
        ArgumentShape, ExtensionRegistry, PropertyContext, PropertyDescriptor, PropertyFunction,
        PropertyInput, PropertyPosition, PropertyRow, PropertyStream, ScalarError,
    };

    struct Repeated;
    struct Rows(u8);
    impl PropertyStream for Rows {
        fn next(
            &mut self,
            _: &PropertyContext<'_>,
        ) -> std::result::Result<Option<PropertyRow>, ScalarError> {
            if self.0 == 0 {
                return Ok(None);
            }
            self.0 -= 1;
            Ok(Some(PropertyRow {
                subject: vec![None],
                object: vec![Some(Term::NamedNode(NamedNode::new_unchecked(format!(
                    "{EX}B"
                ))))],
            }))
        }
    }
    impl PropertyFunction for Repeated {
        fn open<'q>(
            &self,
            _: PropertyContext<'q>,
            input: PropertyInput,
        ) -> std::result::Result<Box<dyn PropertyStream + 'q>, ScalarError> {
            assert!(input.subject[0].is_some());
            Ok(Box::new(Rows(2)))
        }
    }
    let mut registry = ExtensionRegistry::builder();
    registry
        .register_property(
            PropertyDescriptor::new(
                iri,
                ArgumentShape::Term,
                ArgumentShape::Term,
                vec![PropertyPosition::Subject(0)],
                vec![PropertyPosition::Object(0)],
                Repeated,
            )
            .unwrap(),
        )
        .unwrap();
    let mut opts = ql_opts(max_union);
    opts.extensions = Some(registry.build());
    opts
}

#[test]
fn registered_rdf_type_does_not_expand_classes_or_domains() {
    let store = test_store(
        "ex:A a owl:Class . ex:B a owl:Class ; rdfs:subClassOf ex:A .
         ex:p a owl:ObjectProperty ; rdfs:domain ex:A . ex:bob ex:p ex:object .",
    );
    let opts = repeated_property(oxrdf::vocab::rdf::TYPE.as_str(), 64);
    let direct = run_sparql(&store, "SELECT ?v { ex:bob a ?v }", &opts);
    assert_eq!(sorted_rows(&direct), vec![format!("<{EX}B>"); 2]);
    let result = run_sparql(
        &store,
        "SELECT ?v { ex:bob a ex:A . ex:bob ex:p ?v }",
        &opts,
    );
    assert!(
        sorted_rows(&result).is_empty(),
        "{:?}",
        sorted_rows(&result)
    );
    assert_eq!(result.reasoning().unwrap().report.tables, 0);
}

fn check_reflexive_with_registered_type(flat: bool) {
    let store = test_store(
        "ex:knows a owl:ObjectProperty, owl:ReflexiveProperty .
         ex:A a owl:Class . ex:alice a ex:A . ex:dave a owl:NamedIndividual .
         ex:bob ex:friend ex:carol ; ex:knows ex:bob .",
    );
    let query = "SELECT ?x { ?x ex:knows ?x }";
    let opts = repeated_property(oxrdf::vocab::rdf::TYPE.as_str(), 64);
    let result = if flat {
        run_flat_ql_with_opts(&store, query, &opts)
    } else {
        run_sparql(&store, query, &opts)
    };
    // Alice and Dave occur only in stored type assertions. Bob has both
    // an explicit self-edge and a reflexive proof and must appear once.
    let expected = ["alice", "bob", "carol", "dave"].map(|id| format!("<{EX}{id}>"));
    assert_eq!(sorted_rows(&result), expected);
    assert_eq!(result.reasoning().unwrap().report.tables, 0);
}

#[test]
fn registered_type_is_not_called_by_reflexive_individuals_flat() {
    check_reflexive_with_registered_type(true);
}

#[test]
fn registered_type_is_not_called_by_reflexive_individuals_factored() {
    check_reflexive_with_registered_type(false);
}

#[test]
fn registered_callback_keeps_duplicate_rows_after_class_rewriting() {
    let store = test_store(
        "ex:A a owl:Class . ex:B a owl:Class ; rdfs:subClassOf ex:A .
         ex:bob a ex:A, ex:B ; ex:label ex:one . ex:alice a ex:B ; ex:label ex:two .",
    );
    // Bob has two proofs of A. Each distinct subject supplies exactly two rows.
    for cap in [1, 64] {
        let opts = repeated_property("http://ex.org/repeat", cap);
        for query in [
            "SELECT ?v { ?x a ex:A . ?x ex:repeat ?v }",
            "SELECT ?v { _:x ex:repeat ?v . _:x a ex:A }",
            "SELECT ?v { ?x ex:repeat ?v . ?x a ex:A . ?x ex:label ?label }",
        ] {
            let result = run_sparql(&store, query, &opts);
            assert_eq!(
                sorted_rows(&result),
                vec![format!("<{EX}B>"); 4],
                "{query} at cap {cap}"
            );
            assert_eq!(result.reasoning().unwrap().report.tables, 0);
        }
    }
}

#[test]
fn values_factoring_preserves_builtin_and_registered_property_functions_as_constant_predicates() {
    use sparkles_core::sparql::extensions::{
        ArgumentShape, ExtensionRegistry, PropertyContext, PropertyDescriptor, PropertyFunction,
        PropertyInput, PropertyPosition, PropertyRow, PropertyStream, ScalarError,
    };

    const APF_STR: &str = "http://jena.apache.org/ARQ/property#str";
    const APF_STR_LEGACY: &str = "http://jena.hpl.hp.com/ARQ/property#str";
    const CUSTOM_PF: &str = "http://ex.org/customPf";

    // 1. Built-in ARQ `apf:str` (both Apache AND legacy pre-Apache HPL namespaces) as the
    //    queried predicate (with subproperties) AND as a subproperty alternative of
    //    `ex:labelProp`, alongside a class hierarchy forcing factoring.
    for pf_iri in [APF_STR, APF_STR_LEGACY] {
        let mut ttl = String::new();
        ttl.push_str(&deep_class_tree("A", 2, 1, 1));
        ttl.push_str(&format!(
            "<{pf_iri}> a owl:ObjectProperty .\n\
             ex:labelProp a owl:ObjectProperty .\n\
             <{pf_iri}> rdfs:subPropertyOf ex:labelProp .\n"
        ));
        for i in 0..8 {
            ttl.push_str(&format!(
                "ex:strSub{i} a owl:ObjectProperty ; rdfs:subPropertyOf <{pf_iri}> .\n\
                 ex:lpSub{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:labelProp .\n"
            ));
        }
        ttl.push_str(
            "ex:alice a ex:A_l3_0_0_0 ; ex:strSub3 \"stored-str\" ; ex:lpSub5 \"stored-lp\" .\n",
        );
        let s = test_store(&ttl);

        for q in [
            format!("SELECT ?s {{ ?x a ex:A . ?s <{pf_iri}> ?x }}"),
            "SELECT ?s { ?x a ex:A . ?s ex:labelProp ?x }".to_string(),
        ] {
            // Verify rewritten algebra never places apf:str inside a VALUES table.
            let t = tbox(&format!(
                "@prefix ex: <{EX}> . @prefix owl: <http://www.w3.org/2002/07/owl#> . \
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . {ttl}"
            ));
            let rw = rewrite_query(
                &parse(&format!("PREFIX ex: <{EX}> {q}")),
                &[],
                &t,
                64,
                None,
                &|| Ok(()),
            )
            .unwrap()
            .unwrap();
            let sse = rw.query.to_sse();
            assert!(
                sse.contains(&format!("(triple ?s <{pf_iri}> ?x)")),
                "{pf_iri} must remain a constant predicate: {sse}"
            );
            assert!(
                sse.contains("(table "),
                "non-call alternatives still factored: {sse}"
            );

            let factored = run_sparql(&s, &q, &ql_opts(64));
            let flat = run_flat_ql(&s, &q, 4_096, vec![]);
            assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
            let got = sorted_rows(&factored);
            assert!(
                got.contains(&format!("\"{EX}alice\"")),
                "{pf_iri} must execute and yield string form of ex:alice: {got:?}"
            );
            assert_eq!(got, sorted_rows(&flat), "{q} vs flat");
        }
    }

    // 2. Registered application property function as a subproperty alternative of `ex:rel`.
    #[derive(Debug)]
    struct TagPf;
    struct OneRow(Option<PropertyRow>);
    impl PropertyStream for OneRow {
        fn next(
            &mut self,
            _ctx: &PropertyContext<'_>,
        ) -> std::result::Result<Option<PropertyRow>, ScalarError> {
            Ok(self.0.take())
        }
    }
    impl PropertyFunction for TagPf {
        fn open<'query>(
            &self,
            _ctx: PropertyContext<'query>,
            input: PropertyInput,
        ) -> std::result::Result<Box<dyn PropertyStream + 'query>, ScalarError> {
            let row = input.subject.first().and_then(|s| s.as_ref()).map(|t| {
                let out = Term::Literal(oxrdf::Literal::new_simple_literal(format!("pf:{t}")));
                PropertyRow {
                    subject: vec![None],
                    object: vec![Some(out)],
                }
            });
            Ok(Box::new(OneRow(row)))
        }
    }

    let mut reg = ExtensionRegistry::builder();
    reg.register_property(
        PropertyDescriptor::new(
            CUSTOM_PF,
            ArgumentShape::Term,
            ArgumentShape::Term,
            vec![PropertyPosition::Subject(0)],
            vec![PropertyPosition::Object(0)],
            TagPf,
        )
        .unwrap(),
    )
    .unwrap();
    let registry = reg.build();

    let mut ext_ttl = String::new();
    ext_ttl.push_str(&deep_class_tree("A", 2, 1, 1));
    ext_ttl.push_str(&format!(
        "ex:rel a owl:ObjectProperty .\n\
         <{CUSTOM_PF}> a owl:ObjectProperty ; rdfs:subPropertyOf ex:rel .\n"
    ));
    for i in 0..8 {
        ext_ttl.push_str(&format!(
            "ex:relSub{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:rel .\n"
        ));
    }
    ext_ttl.push_str("ex:bob a ex:A_l2_0_0 ; ex:relSub4 \"stored-rel\" .\n");
    let ext_store = test_store(&ext_ttl);
    let ext_q = "SELECT ?v { ?x a ex:A . ?x ex:rel ?v }";

    let mut factored_opts = ql_opts(64);
    factored_opts.extensions = Some(registry.clone());
    let factored = run_sparql(&ext_store, ext_q, &factored_opts);
    assert_eq!(factored.reasoning().unwrap().report.tables, 0);

    let mut flat_opts = ql_opts(4_096);
    flat_opts.extensions = Some(registry);
    let flat = run_flat_ql_with_opts(&ext_store, ext_q, &flat_opts);
    let got = sorted_rows(&factored);
    assert_eq!(got, vec!["\"stored-rel\""]);
    // An explicitly invoked function never inherits stored subproperties.
    ext_ttl.push_str("ex:stored a owl:ObjectProperty ; rdfs:subPropertyOf ex:customPf . ex:bob ex:stored \"decoy\" .");
    let calls = test_store(&ext_ttl);
    let explicit = "SELECT ?v { ?x a ex:A . ?x ex:customPf ?v }";
    assert_eq!(
        sorted_rows(&run_sparql(&calls, explicit, &factored_opts)),
        vec![format!("\"pf:<{EX}bob>\"")]
    );
    assert_eq!(got, sorted_rows(&flat));
}

#[test]
fn values_factoring_fresh_vars_do_not_collide_with_user_ql_vars_initial_bindings_or_bnodes() {
    let mut ttl = String::new();
    ttl.push_str(&deep_prop_tree("p", 2, 1, 1));
    ttl.push_str(&deep_class_tree("A", 2, 1, 1));
    ttl.push_str(
        "ex:domP a owl:ObjectProperty ; rdfs:domain ex:A_l1_0 .\n\
         ex:s1 a ex:A_l3_0_0_0 ; ex:p_l2_0_0 ex:o1 , ex:o2 .\n\
         ex:s2 ex:domP ex:u1 ; ex:p_l1_1 ex:o3 .\n",
    );
    let s = test_store(&ttl);
    // User query explicitly names ?__ql1 and ?__ql2, includes a BGP blank node _:b,
    // and passes initial bindings on ?__ql3 (and ?__ql1) while factoring allocates fresh
    // VALUES variables, blank-node projection variables, and T::Free domain witnesses.
    let q = "SELECT ?__ql1 ?__ql2 { ?__ql1 a ex:A . ?__ql1 ex:p _:b . ?__ql2 a ex:A }";
    let bindings_cases = vec![
        vec![(
            "__ql3".to_string(),
            Term::NamedNode(NamedNode::new_unchecked(format!("{EX}unused"))),
        )],
        vec![(
            "__ql1".to_string(),
            Term::NamedNode(NamedNode::new_unchecked(format!("{EX}s1"))),
        )],
    ];
    for initial in bindings_cases {
        let mut opts = ql_opts(64);
        opts.initial_bindings = initial.clone();
        let factored = run_sparql(&s, q, &opts);
        let flat = run_flat_ql(&s, q, 4_096, initial);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0);
        assert_eq!(sorted_rows(&factored), sorted_rows(&flat));
        assert!(!sorted_rows(&factored).is_empty());
    }
}

#[test]
fn values_factoring_representative_owl2_ql_positive_and_negative_entailment_cases() {
    // Representative positive & negative OWL 2 QL entailment patterns embedded inside
    // hierarchies wide enough to exercise the pre-expansion factored path directly.
    let mut ttl = String::new();
    ttl.push_str(&deep_class_tree("Person", 2, 1, 1));
    ttl.push_str(&deep_class_tree("Course", 2, 1, 1));
    ttl.push_str(&deep_prop_tree("teaches", 2, 1, 1));
    ttl.push_str(&deep_prop_tree("attends", 2, 1, 1));
    ttl.push_str(
        "ex:taughtBy a owl:ObjectProperty ; owl:inverseOf ex:teaches .\n\
         ex:Faculty a owl:Class ; rdfs:subClassOf ex:Person_l1_0 ;\n\
             rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches_l2_0_0 ;\n\
                 owl:someValuesFrom ex:Course_l1_0 ] .\n\
         ex:teaches rdfs:domain ex:Person .\n\
         ex:teaches rdfs:range ex:Course .\n\
         ex:ann a ex:Faculty .\n\
         ex:bob a ex:Person_l3_0_0_0 .\n\
         ex:c1 ex:taughtBy ex:carol .\n\
         ex:dan ex:attends_l2_0_0 ex:c1 .\n",
    );
    let s = test_store(&ttl);
    let cases = [
        // Positive entailment: qualified existential implies anonymous witness of Course + Person.
        ("ASK { ex:ann ex:teaches ?c . ?c a ex:Course }", true),
        // Positive entailment: inverse role + domain/range entailment.
        (
            "ASK { ex:carol a ex:Person . ex:c1 a ex:Course . ex:carol ex:teaches ex:c1 }",
            true,
        ),
        // Positive entailment: subclass + subproperty join.
        ("ASK { ex:dan ex:attends ?c . ?c a ex:Course }", true),
        // Negative non-entailment: ex:bob is a Person, NOT a Faculty, so no teaches witness.
        ("ASK { ex:bob ex:teaches ?c . ?c a ex:Course }", false),
        // Negative non-entailment: ex:ann teaches a Course, NOT attends one.
        ("ASK { ex:ann ex:attends ?c . ?c a ex:Course }", false),
        // Negative non-entailment: ex:c1 is a Course, NOT a Person.
        ("ASK { ex:c1 a ex:Person . ex:dan ex:attends ex:c1 }", false),
    ];
    for (q, expected) in cases {
        let factored = run_sparql(&s, q, &ql_opts(128));
        let flat = run_flat_ql(&s, q, 8_192, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        assert_eq!(factored.boolean, expected, "{q}");
        assert_eq!(factored.boolean, flat.boolean, "{q} vs flat");
    }
}

/// Item 985 (r2): the rewritten query's datatype filter and the fallback's `inValueSpace`
/// builtin hold of the same literals, since both read [`in_value_space`]: each datatype's
/// filter, run as SPARQL over a store of literals, keeps exactly the literals the
/// function accepts.
#[test]
fn the_datatype_filter_holds_where_the_value_space_test_does() {
    let xsd = |l: &str| format!("http://www.w3.org/2001/XMLSchema#{l}");
    let literals: Vec<oxrdf::Literal> = [
        ("5", "integer"),
        ("-3", "integer"),
        ("0", "nonNegativeInteger"),
        ("300", "integer"),
        ("-129", "integer"),
        ("-128", "integer"),
        ("127.0", "decimal"),
        ("128.0", "decimal"),
        ("7", "byte"),
        ("5.0", "decimal"),
        ("5.5", "decimal"),
        ("-2.0", "decimal"),
        ("0.0", "decimal"),
        ("2.5", "double"),
        ("x", "string"),
        ("x", "token"),
        ("en", "language"),
        ("2020-01-01T00:00:00Z", "dateTimeStamp"),
        ("2020-01-01T00:00:00", "dateTime"),
    ]
    .into_iter()
    .map(|(v, t)| oxrdf::Literal::new_typed_literal(v, NamedNode::new_unchecked(xsd(t))))
    .chain([
        oxrdf::Literal::new_language_tagged_literal_unchecked("bonjour", "fr"),
        oxrdf::Literal::new_simple_literal("plain"),
    ])
    .collect();
    let mut ttl = String::new();
    for (i, l) in literals.iter().enumerate() {
        ttl.push_str(&format!("ex:s{i} ex:v {l} .\n"));
    }
    let s = test_store(&ttl);
    let datatypes = [
        xsd("integer"),
        xsd("nonNegativeInteger"),
        xsd("positiveInteger"),
        xsd("byte"),
        xsd("unsignedByte"),
        xsd("decimal"),
        xsd("double"),
        xsd("string"),
        xsd("token"),
        xsd("dateTime"),
        "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral".to_string(),
        "http://www.w3.org/2002/07/owl#real".to_string(),
    ];
    let v = Variable::new_unchecked("v");
    for dt in &datatypes {
        let q = format!(
            "PREFIX ex: <{EX}> SELECT ?s {{ ?s ex:v ?v FILTER({}) }}",
            datatype_filter(&v, dt)
        );
        let got: FxHashSet<String> =
            sparkles_core::sparql::query(s.snapshot(), &q, &Default::default())
                .unwrap_or_else(|e| panic!("{q}: {e}"))
                .rows()
                .unwrap()
                .iter()
                .map(|r| r.values()[0].as_ref().unwrap().to_string())
                .collect();
        let want: FxHashSet<String> = literals
            .iter()
            .enumerate()
            .filter(|(_, l)| in_value_space(l, dt))
            .map(|(i, _)| format!("<{EX}s{i}>"))
            .collect();
        assert_eq!(got, want, "{dt}: {q}");
    }
    let dec =
        |v: &str| oxrdf::Literal::new_typed_literal(v, NamedNode::new_unchecked(xsd("decimal")));
    assert!(in_value_space(&dec("5.0"), &xsd("nonNegativeInteger")));
    assert!(!in_value_space(&dec("5.5"), &xsd("nonNegativeInteger")));
    assert!(!in_value_space(&dec("-1.0"), &xsd("nonNegativeInteger")));
    assert!(in_value_space(&dec("300.00"), &xsd("integer")));
    assert!(!in_value_space(&dec("300.0"), &xsd("byte")));
}

/// Item 985 (r2): the value space of a datatype is within another's as the rewriting
/// reads them.
#[test]
fn a_datatype_is_within_the_wider_ones() {
    let xsd = |l: &str| format!("http://www.w3.org/2001/XMLSchema#{l}");
    let plain = "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral";
    for (sub, sup) in [
        (xsd("nonNegativeInteger"), xsd("integer")),
        (xsd("positiveInteger"), xsd("nonNegativeInteger")),
        (xsd("byte"), xsd("short")),
        (xsd("unsignedByte"), xsd("nonNegativeInteger")),
        (xsd("int"), xsd("decimal")),
        (xsd("string"), plain.to_string()),
        (xsd("token"), xsd("string")),
    ] {
        assert!(datatype_within(&sub, &sup), "{sub} ⊑ {sup}");
    }
    for (sub, sup) in [
        (xsd("integer"), xsd("nonNegativeInteger")),
        (xsd("decimal"), xsd("integer")),
        (xsd("short"), xsd("byte")),
        (xsd("byte"), xsd("unsignedByte")),
        (plain.to_string(), xsd("string")),
        (xsd("double"), xsd("decimal")),
    ] {
        assert!(!datatype_within(&sub, &sup), "{sub} ⋢ {sup}");
    }
}

/// Item 985 (r2): the triples of undeclared terms are read as their inclusions, and a
/// triple that a declaration of a conflicting kind keeps from mapping is not, nor one
/// whose terms the recovered triples themselves give conflicting kinds.
#[test]
fn a_conflicting_declaration_blocks_the_recovery() {
    let t = tbox(&format!(
        "{PREFIXES} ex:p a owl:DatatypeProperty . ex:p owl:inverseOf ex:q ."
    ));
    assert_eq!(t.untyped, 0, "{t:?}");
    let q = t.lookup("http://ex.org/q");
    assert!(
        q.is_none_or(|q| t.roles.get(&q).is_none_or(Vec::is_empty)),
        "{t:?}"
    );
    // an annotation property has no subproperty inclusion with a data property
    let t = tbox(&format!(
        "{PREFIXES} ex:n a owl:AnnotationProperty . ex:n rdfs:subPropertyOf ex:m ."
    ));
    assert_eq!(t.untyped, 0, "{t:?}");
    // a class range and a datatype range of one undeclared property conflict
    let t = tbox(&format!(
        "{PREFIXES} ex:u rdfs:subPropertyOf ex:w . ex:u rdfs:range ex:K . \
         ex:u rdfs:range xsd:string ."
    ));
    let u = t.lookup("http://ex.org/u");
    assert!(
        u.is_none_or(|u| !t
            .concepts
            .get(&Basic::Class(
                t.lookup("http://ex.org/K").unwrap_or(u32::MAX)
            ))
            .is_some_and(|v| v.contains(&Basic::Exists(Role { p: u, inv: true })))),
        "{t:?}"
    );
    // without a conflict the subproperty triple of undeclared properties is read
    let t = tbox(&format!("{PREFIXES} ex:u rdfs:subPropertyOf ex:w ."));
    assert_eq!(t.untyped, 1, "{t:?}");
}

/// Item 985 (r2): the kept TBoxes stay at most [`KEPT_TBOXES`], with one entry per key,
/// however queries interleave: an entry is checked as a copy and kept again under the
/// lock, where a later anchor wins.
#[test]
fn the_kept_tboxes_stay_bounded_with_one_entry_per_key() {
    let _kept = KEPT_TEST_LOCK.lock();
    clear();
    let tbox = Arc::new(Tbox::default());
    let entry = |graph: usize, commit: u64| Kept {
        generation: 1,
        graphs: Arc::from([Id(graph as u64)]),
        commit,
        delta: Default::default(),
        tbox: tbox.clone(),
        bytes: 0,
    };
    for i in 0..KEPT_TBOXES {
        keep(entry(i, 1));
    }
    // a copy checked meanwhile, kept again twice, and an older copy after a newer one
    keep(entry(3, 5));
    keep(entry(3, 5));
    keep(entry(3, 2));
    {
        let kept = TBOXES.lock();
        assert_eq!(kept.len(), KEPT_TBOXES);
        let k3: Vec<u64> = kept
            .iter()
            .filter(|e| e.matches(1, &[Id(3)]))
            .map(|e| e.commit)
            .collect();
        assert_eq!(k3, vec![5]);
    }
    // a new key drops the oldest entry
    keep(entry(KEPT_TBOXES, 1));
    {
        let kept = TBOXES.lock();
        assert_eq!(kept.len(), KEPT_TBOXES);
        assert!(!kept.iter().any(|e| e.matches(1, &[Id(0)])));
        let mut keys: Vec<_> = kept.iter().map(|e| e.graphs.as_ref()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), KEPT_TBOXES);
    }
    // concurrent hits and misses on full cache keep the bound
    std::thread::scope(|scope| {
        for t in 0..8 {
            let entry = &entry;
            scope.spawn(move || {
                for i in 0..64u64 {
                    keep(entry(((t + i) % 12) as usize, i));
                }
            });
        }
    });
    let kept = TBOXES.lock();
    assert!(kept.len() <= KEPT_TBOXES);
    let mut keys: Vec<_> = kept.iter().map(|e| e.graphs.as_ref()).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), kept.len());
    drop(kept);
    clear();
}

/// Item 985 (r2): the right side of `LATERAL` and the pattern of `EXISTS` read only
/// their free variables, so a subquery's hidden `?c` leaves the outer one undistinguished.
#[test]
fn a_subquery_hides_its_unprojected_variables() {
    let onto = "ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
                owl:someValuesFrom owl:Thing ] .";
    for q in [
        "ASK { ex:ann ex:teaches ?c LATERAL { SELECT ?z { ?z ex:advises ?c } } }",
        "ASK { ex:ann ex:teaches ?c FILTER EXISTS { SELECT ?z { ?z ex:advises ?c } } }",
        "ASK { ex:ann ex:teaches ?c LATERAL { SELECT ?z (COUNT(?c) AS ?n) { ?z ex:advises ?c } GROUP BY ?z } }",
    ] {
        let r = rewritten(onto, q, 1024);
        assert_eq!(branches(&r)[0], 2, "{q}: {}", r.query.to_sse());
    }
    for q in [
        "ASK { ex:ann ex:teaches ?c LATERAL { SELECT ?c { ?z ex:advises ?c } } }",
        "ASK { ex:ann ex:teaches ?c LATERAL { ?z ex:advises ?c } }",
    ] {
        let r = rewritten(onto, q, 1024);
        assert!(
            branches(&r).first().is_none_or(|&n| n != 2),
            "{q}: {}",
            r.query.to_sse()
        );
    }
}

/// Item 985 (r2) measurement, run by hand in a release build: the anti-join against the
/// wider groups beside the per-row `NOT EXISTS` it replaced, on a sparse workload (few
/// subjects left to an unnamed individual, many that the wider branches name) and a
/// dense one. The wider groups are a union, which `NOT EXISTS` evaluates per row.
///
/// `mbx test --release -p sparkles-reasoner --lib -- --ignored --nocapture
/// witness_check_measurement`, with `QL_WITNESS_N` subjects (default 200000).
#[test]
#[ignore]
fn witness_check_measurement() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            WITNESS_CHECK.set(None);
        }
    }
    let n: usize = std::env::var("QL_WITNESS_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200_000);
    let onto = "ex:Professor a owl:Class . ex:teaches a owl:ObjectProperty . \
                ex:lectures a owl:ObjectProperty ; rdfs:subPropertyOf ex:teaches . \
                ex:tutors a owl:ObjectProperty ; rdfs:subPropertyOf ex:teaches . \
                ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
                owl:someValuesFrom owl:Thing ] .\n";
    let props = ["teaches", "lectures", "tutors"];
    let workload = |n: usize, professors: usize| {
        let mut ttl = String::from(onto);
        for i in 0..n {
            ttl.push_str(&format!("ex:t{i} ex:{} ex:c{i} .\n", props[i % 3]));
        }
        // the professors: those of the dense workload teach every other one, and the
        // sparse workload's teach nothing
        for j in 0..professors {
            let x = if professors == n { j } else { n + j };
            ttl.push_str(&format!("ex:t{x} a ex:Professor .\n"));
        }
        test_store(&ttl)
    };
    let q = "SELECT ?x { ?x ex:teaches ?c }";
    for (name, professors) in [("sparse", 16), ("medium", n / 10), ("dense", n)] {
        let s = workload(n, professors);
        let mut out = Vec::new();
        for plan in [Some(false), Some(true), None] {
            WITNESS_CHECK.set(plan);
            let _reset = Reset;
            let opts = ql_opts(1024);
            // one warm-up, then the median of five
            let rows = run_sparql(&s, q, &opts).rows().unwrap().len();
            let mut times = Vec::new();
            let mut peak = 0;
            for _ in 0..5 {
                let t0 = std::time::Instant::now();
                let (r, p) = crate::alloc_probe::peak_of(|| run_sparql(&s, q, &opts));
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(r.rows().unwrap().len(), rows);
                peak = peak.max(p);
            }
            times.sort_by(f64::total_cmp);
            out.push((plan, rows, times[2], peak));
        }
        for (plan, rows, ms, peak) in out {
            eprintln!(
                "witness check {name:6} n={n} {:12} rows={rows} median={ms:.1} ms peak={:.1} MiB",
                match plan {
                    Some(true) => "per-row",
                    Some(false) => "anti-join",
                    None => "chosen",
                },
                peak as f64 / (1024.0 * 1024.0)
            );
        }
    }
}

/// Item 985 (r2): the statistics choose the check of the rows left to unnamed
/// individuals: `NOT EXISTS` for a group with far fewer rows than its wider groups, which
/// probes them, and one anti-join otherwise or without statistics.
#[test]
fn the_statistics_choose_the_check_of_rows_left_to_unnamed_individuals() {
    let onto = "ex:Professor a owl:Class . ex:teaches a owl:ObjectProperty . \
                ex:lectures a owl:ObjectProperty ; rdfs:subPropertyOf ex:teaches . \
                ex:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:teaches ; \
                owl:someValuesFrom owl:Thing ] .\n";
    let t = tbox(&format!("{PREFIXES} {onto}"));
    let q = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?x {{ ?x ex:teaches ?c }}"
    ));
    let sse = |snap: Option<&sparkles_core::store::Snapshot>| {
        let budget = crate::budget::Budget::with_parent(None, None);
        rewrite_query_in_budget_with_extensions(
            &q,
            &[],
            &t,
            &[],
            1024,
            &budget,
            None,
            snap,
            &|| Ok(()),
        )
        .unwrap()
        .unwrap()
        .into_rewritten()
        .query
        .to_sse()
    };
    let mut ttl = String::from(onto);
    for i in 0..200 {
        ttl.push_str(&format!("ex:t{i} ex:teaches ex:c{i} .\n"));
    }
    let mut sparse = ttl.clone();
    sparse.push_str("ex:p a ex:Professor .\n");
    let sparse = test_store(&sparse);
    let got = sse(Some(&sparse.snapshot()));
    assert!(
        got.contains("(! (exists") && !got.contains("antijoin"),
        "{got}"
    );
    let mut dense = ttl;
    for i in 0..200 {
        dense.push_str(&format!("ex:t{i} a ex:Professor .\n"));
    }
    let dense = test_store(&dense);
    let got = sse(Some(&dense.snapshot()));
    assert!(
        got.contains("antijoin") && !got.contains("(! (exists"),
        "{got}"
    );
    let got = sse(None);
    assert!(
        got.contains("antijoin") && !got.contains("(! (exists"),
        "{got}"
    );
    // both give the same rows
    for s in [&sparse, &dense] {
        let mut rows = Vec::new();
        for plan in [Some(false), Some(true)] {
            WITNESS_CHECK.set(plan);
            rows.push(sorted_rows(&run_sparql(
                s,
                "SELECT ?x { ?x ex:teaches ?c }",
                &ql_opts(1024),
            )));
        }
        WITNESS_CHECK.set(None);
        assert_eq!(rows[0], rows[1]);
    }
}

// ------------------------------------------------ indexed subsumption & mask-index tests

/// Reference O(B^2) pairwise subsumption filter for exact parity tests.
fn pairwise_prune_cq(order: &[Cq]) -> Vec<Cq> {
    let sets: Vec<FxHashSet<Atom>> = order
        .iter()
        .map(|q| q.atoms.iter().copied().collect())
        .collect();
    let vars: Vec<FxHashSet<u32>> = order.iter().map(|q| q.bound_vars()).collect();
    order
        .iter()
        .enumerate()
        .filter(|&(i, _)| {
            !(0..order.len()).any(|j| {
                j != i
                    && order[j].binds == order[i].binds
                    && vars[j] == vars[i]
                    && sets[j].len() < sets[i].len()
                    && sets[j].is_subset(&sets[i])
            })
        })
        .map(|(_, q)| q.clone())
        .collect()
}

fn pairwise_prune_fcq(order: &[FCq]) -> Vec<FCq> {
    let sets: Vec<FxHashSet<FAtom>> = order
        .iter()
        .map(|q| q.atoms.iter().copied().collect())
        .collect();
    let vars: Vec<FxHashSet<u32>> = order.iter().map(|q| q.bound_vars()).collect();
    order
        .iter()
        .enumerate()
        .filter(|&(i, _)| {
            !(0..order.len()).any(|j| {
                j != i
                    && order[j].binds == order[i].binds
                    && vars[j] == vars[i]
                    && sets[j].len() < sets[i].len()
                    && sets[j].is_subset(&sets[i])
            })
        })
        .map(|(_, q)| q.clone())
        .collect()
}

fn norm_cq(mut atoms: Vec<Atom>, mut binds: Vec<(u32, T)>) -> Cq {
    atoms.sort_unstable();
    atoms.dedup();
    binds.sort_unstable();
    binds.dedup();
    Cq { atoms, binds }
}

fn norm_fcq(mut atoms: Vec<FAtom>, mut binds: Vec<(u32, T)>) -> FCq {
    atoms.sort_unstable();
    atoms.dedup();
    binds.sort_unstable();
    binds.dedup();
    FCq { atoms, binds }
}

#[test]
fn indexed_subsumption_matches_pairwise_on_edge_cases() {
    let budget = crate::budget::Budget::with_parent(None, None);

    // 1. Flat Cq edge cases: equal counts with different var IDs, constants, aliases,
    //    inverses (swapped endpoints), datatype IDs, Top, Free, and empty-atom branch.
    let cqs = vec![
        // Equal atom count, different var IDs -> neither subsumes the other.
        norm_cq(vec![Atom::C(1, T::Var(0))], vec![]),
        norm_cq(vec![Atom::C(1, T::Var(1))], vec![]),
        // Same binds, different bound vars (extra var 1 in second) -> must NOT subsume.
        norm_cq(vec![Atom::C(1, T::Var(0))], vec![]),
        norm_cq(vec![Atom::C(1, T::Var(0)), Atom::C(2, T::Var(1))], vec![]),
        // Same binds & same bound vars, strict subset -> second MUST be subsumed.
        norm_cq(vec![Atom::C(1, T::Var(0)), Atom::C(2, T::Var(0))], vec![]),
        // Aliased binds: (1 -> Var(0)) vs (2 -> Var(0)) -> different binds, no cross-subsumption.
        norm_cq(vec![Atom::C(1, T::Var(0))], vec![(1, T::Var(0))]),
        norm_cq(
            vec![Atom::C(1, T::Var(0)), Atom::R(3, T::Var(0), T::Free)],
            vec![(1, T::Var(0))],
        ),
        norm_cq(
            vec![Atom::C(1, T::Var(0)), Atom::R(3, T::Var(0), T::Free)],
            vec![(2, T::Var(0))],
        ),
        // Constants vs variables and distinct constants.
        norm_cq(
            vec![Atom::R(5, T::Var(0), T::Const(0))],
            vec![(1, T::Const(0))],
        ),
        norm_cq(
            vec![
                Atom::R(5, T::Var(0), T::Const(0)),
                Atom::R(5, T::Var(0), T::Const(1)),
            ],
            vec![(1, T::Const(0))],
        ),
        norm_cq(
            vec![Atom::R(5, T::Var(0), T::Const(1))],
            vec![(1, T::Const(1))],
        ),
        // Forward vs swapped (inverse) endpoints.
        norm_cq(vec![Atom::R(7, T::Var(0), T::Var(1))], vec![]),
        norm_cq(vec![Atom::R(7, T::Var(1), T::Var(0))], vec![]),
        norm_cq(
            vec![
                Atom::R(7, T::Var(0), T::Var(1)),
                Atom::R(7, T::Var(1), T::Var(0)),
            ],
            vec![],
        ),
        // Distinct datatype IDs on Rd must not cross-subsume.
        norm_cq(vec![Atom::Rd(8, T::Var(0), 100)], vec![]),
        norm_cq(vec![Atom::Rd(8, T::Var(0), 101)], vec![]),
        norm_cq(
            vec![Atom::Rd(8, T::Var(0), 100), Atom::Rd(8, T::Var(0), 101)],
            vec![],
        ),
        // Empty-atom branch (all vars bound to constants) subsumes non-empty branch with same binds/vars.
        norm_cq(vec![], vec![(0, T::Const(2))]),
        norm_cq(vec![Atom::C(9, T::Const(2))], vec![(0, T::Const(2))]),
        norm_cq(vec![Atom::Top(T::Var(0))], vec![(0, T::Const(2))]),
        // Same binds, but extra bound var via Top(Var(1)) -> NOT subsumed by empty-atom branch.
        norm_cq(vec![Atom::Top(T::Var(1))], vec![(0, T::Const(2))]),
    ];
    // Deduplicate input just like PerfectRef's `seen` set guarantees.
    let mut uniq_cqs = Vec::new();
    let mut seen_cq = FxHashSet::default();
    for q in cqs {
        if seen_cq.insert(q.clone()) {
            uniq_cqs.push(q);
        }
    }
    let want_cq = pairwise_prune_cq(&uniq_cqs);
    let got_cq = prune::prune_subsumed(
        uniq_cqs,
        |q| q.atoms.as_slice(),
        |q| q.binds.as_slice(),
        fill_bound_vars,
        &budget,
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(got_cq, want_cq);
    assert_eq!(budget.used(), 0);

    // 2. Hierarchy-factored FCq edge cases including `R` vs `InvR`.
    let fcqs = vec![
        norm_fcq(vec![FAtom::R(1, T::Var(0), T::Var(1))], vec![]),
        norm_fcq(vec![FAtom::InvR(1, T::Var(0), T::Var(1))], vec![]),
        norm_fcq(
            vec![
                FAtom::R(1, T::Var(0), T::Var(1)),
                FAtom::InvR(1, T::Var(0), T::Var(1)),
            ],
            vec![],
        ),
        norm_fcq(vec![FAtom::C(2, T::Var(0))], vec![(1, T::Const(0))]),
        norm_fcq(
            vec![FAtom::C(2, T::Var(0)), FAtom::C(3, T::Var(0))],
            vec![(1, T::Const(0))],
        ),
        norm_fcq(
            vec![FAtom::C(2, T::Var(0)), FAtom::C(3, T::Var(1))],
            vec![(1, T::Const(0))],
        ),
    ];
    let want_fcq = pairwise_prune_fcq(&fcqs);
    let got_fcq = prune::prune_subsumed(
        fcqs,
        |q| q.atoms.as_slice(),
        |q| q.binds.as_slice(),
        fill_bound_vars_factored,
        &budget,
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(got_fcq, want_fcq);
    assert_eq!(budget.used(), 0);
}

#[test]
fn indexed_subsumption_matches_pairwise_on_dense_generated_branches() {
    let budget = crate::budget::Budget::with_parent(None, None);
    // Deterministic xorshift64 generator producing dense overlapping atom signatures
    // over a small alphabet of atoms and binds so many chains of subsets occur.
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let pool_atoms = [
        Atom::C(0, T::Var(0)),
        Atom::C(1, T::Var(0)),
        Atom::C(2, T::Var(1)),
        Atom::R(0, T::Var(0), T::Var(1)),
        Atom::R(0, T::Var(1), T::Var(0)),
        Atom::R(1, T::Var(0), T::Free),
        Atom::R(2, T::Const(0), T::Var(1)),
        Atom::Rd(3, T::Var(0), 10),
        Atom::Rd(3, T::Var(0), 11),
        Atom::Top(T::Var(0)),
    ];
    let pool_binds: [Vec<(u32, T)>; 4] = [
        vec![],
        vec![(2, T::Var(0))],
        vec![(2, T::Const(0))],
        vec![(1, T::Const(1)), (2, T::Var(0))],
    ];

    let mut seen = FxHashSet::default();
    let mut branches = Vec::new();
    for _ in 0..450 {
        let len = (next_u64() % 6) as usize;
        let mut atoms = Vec::with_capacity(len);
        for _ in 0..len {
            let idx = (next_u64() as usize) % pool_atoms.len();
            atoms.push(pool_atoms[idx]);
        }
        let binds = pool_binds[(next_u64() as usize) % pool_binds.len()].clone();
        let cq = norm_cq(atoms, binds);
        if seen.insert(cq.clone()) {
            branches.push(cq);
        }
    }

    let want = pairwise_prune_cq(&branches);
    let got = prune::prune_subsumed(
        branches,
        |q| q.atoms.as_slice(),
        |q| q.binds.as_slice(),
        fill_bound_vars,
        &budget,
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(got, want);
    assert_eq!(budget.used(), 0);
}

#[test]
fn indexed_subsumption_and_mask_index_cancel_cleanly_during_probe() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let pool = sparkles_core::sparql::pool::QueryPool::new(4 << 20);
    let budget = crate::budget::Budget::with_parent(Some(4 << 20), Some(pool.work_parent()));

    // Build a single bucket with many pairwise-incomparable 3-atom signatures followed by
    // longer 5-atom signatures that force deep trie probes (crossing > 256 probe steps).
    let mut branches = Vec::new();
    for a in 0u32..16 {
        for b in (a + 1)..16 {
            let cq = norm_cq(
                vec![
                    Atom::C(a, T::Var(0)),
                    Atom::C(b, T::Var(0)),
                    Atom::C(100 + a * 16 + b, T::Var(0)),
                ],
                vec![],
            );
            branches.push(cq);
        }
    }
    for k in 0u32..40 {
        let cq = norm_cq(
            vec![
                Atom::C(k % 12, T::Var(0)),
                Atom::C((k + 1) % 12, T::Var(0)),
                Atom::C((k + 2) % 12, T::Var(0)),
                Atom::C((k + 3) % 12, T::Var(0)),
                Atom::C(500 + k, T::Var(0)),
            ],
            vec![],
        );
        branches.push(cq);
    }

    // First verify normal run polls stop multiple times during pruning.
    let polls = AtomicUsize::new(0);
    let pruned = prune::prune_subsumed(
        branches.clone(),
        |q| q.atoms.as_slice(),
        |q| q.binds.as_slice(),
        fill_bound_vars,
        &budget,
        &|| {
            polls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        },
    )
    .unwrap();
    assert!(!pruned.is_empty());
    let total_polls = polls.load(Ordering::Relaxed);
    assert!(
        total_polls >= 4,
        "expected >= 4 stop polls during dense trie build/probe, got {total_polls}"
    );
    assert_eq!(budget.used(), 0);

    // Cancel strictly in the second half (during trie probe) and verify 0 credit leak.
    let cancel_at = total_polls - 1;
    let seen = AtomicUsize::new(0);
    let err = prune::prune_subsumed(
        branches,
        |q| q.atoms.as_slice(),
        |q| q.binds.as_slice(),
        fill_bound_vars,
        &budget,
        &|| {
            if seen.fetch_add(1, Ordering::Relaxed) >= cancel_at {
                return Err(sparkles_core::Error::Cancelled);
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(matches!(err, sparkles_core::Error::Cancelled), "{err:?}");
    assert_eq!(budget.used(), 0);

    // MaskIndex parity (both < 64 bitset path and >= 64 sorted-slice path) + cancellation.
    for var_offset in [0u32, 64u32] {
        let mut masks: Vec<Vec<u32>> = Vec::new();
        for bits in 0u32..32 {
            let mut m = Vec::new();
            for b in 0..5 {
                if (bits & (1 << b)) != 0 {
                    m.push(var_offset + b);
                }
            }
            masks.push(m);
        }
        // Add extra wide groups so `strict_supersets` crosses 256 steps on cancellation test.
        for extra in 0..300u32 {
            masks.push(vec![
                var_offset,
                var_offset + 1,
                var_offset + 10 + (extra % 5),
            ]);
        }
        for m in &mut masks {
            m.sort_unstable();
            m.dedup();
        }
        let idx =
            prune::MaskIndex::build(masks.iter().map(Vec::as_slice).collect(), &budget, &|| {
                Ok(())
            })
            .unwrap();
        let mut got = Vec::new();
        for target in &masks[..32] {
            idx.strict_supersets(target, &mut got, &|| Ok(())).unwrap();
            let want: Vec<usize> = masks
                .iter()
                .enumerate()
                .filter(|(_, s)| s.len() > target.len() && target.iter().all(|v| s.contains(v)))
                .map(|(i, _)| i)
                .collect();
            assert_eq!(got, want, "offset={var_offset} target={target:?}");
        }
        // Cancel inside strict_supersets on empty mask (>300 entries).
        let cancel_err = idx
            .strict_supersets(&[], &mut got, &|| Err(sparkles_core::Error::Cancelled))
            .unwrap_err();
        assert!(
            matches!(cancel_err, sparkles_core::Error::Cancelled),
            "{cancel_err:?}"
        );
        drop(idx);
        assert_eq!(budget.used(), 0);
    }
    drop(budget);
    assert_eq!(pool.granted(), 0);
}

// ------------------------------------------ factored multi-atom & cap contract tests

fn count_gp_nodes(gp: &GraphPattern) -> usize {
    use GraphPattern as G;
    1 + match gp {
        G::Bgp { .. } | G::Path { .. } | G::Values { .. } => 0,
        G::Join { left, right }
        | G::Lateral { left, right }
        | G::Union { left, right }
        | G::Minus { left, right }
        | G::SemiJoin { left, right }
        | G::AntiJoin { left, right }
        | G::LeftJoin { left, right, .. } => count_gp_nodes(left) + count_gp_nodes(right),
        G::Graph { inner, .. }
        | G::Service { inner, .. }
        | G::Filter { inner, .. }
        | G::Extend { inner, .. }
        | G::Assign { inner, .. }
        | G::Unfold { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Project { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner }
        | G::Slice { inner, .. }
        | G::Group { inner, .. } => count_gp_nodes(inner),
    }
}

fn query_gp_nodes(q: &Query) -> usize {
    match q {
        Query::Select { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Construct { pattern, .. } => count_gp_nodes(pattern),
        Query::Describe { .. } => 0,
    }
}

/// Build a shared-root ontology with `k` independent factors (`ex:A0..ex:A{k-1}`), each
/// having `m` heterogeneous rewrites mixing class scans, forward roles, inverse roles, and
/// `Rd` datatype existentials (including `xsd:nonNegativeInteger` and `rdf:PlainLiteral`).
fn heterogeneous_shared_root_ttl(k: usize, m: usize) -> String {
    let mut ttl = String::from(
        "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
         @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n",
    );
    let extra_dts = [
        "xsd:nonNegativeInteger",
        "rdf:PlainLiteral",
        "xsd:string",
        "xsd:dateTime",
        "xsd:decimal",
        "xsd:boolean",
    ];
    for i in 0..k {
        ttl.push_str(&format!("ex:A{i} a owl:Class .\n"));
        if m >= 2 {
            ttl.push_str(&format!(
                "ex:pf{i} a owl:ObjectProperty ; rdfs:domain ex:A{i} .\n"
            ));
        }
        if m >= 3 {
            ttl.push_str(&format!(
                "ex:pr{i} a owl:ObjectProperty ; rdfs:range ex:A{i} .\n"
            ));
        }
        for d_idx in 0..m.saturating_sub(3) {
            let dt = extra_dts[d_idx % extra_dts.len()];
            ttl.push_str(&format!(
                "ex:pd{i}_{d_idx} a owl:DatatypeProperty .\n\
                 [ a owl:Restriction ; owl:onProperty ex:pd{i}_{d_idx} ; \
                   owl:someValuesFrom {dt} ] rdfs:subClassOf ex:A{i} .\n"
            ));
        }
    }
    ttl
}

#[test]
fn factored_shared_root_six_by_four_heterogeneous_scales_linearly_and_matches_flat() {
    // 1. k = 6 independent 4-way heterogeneous factors (4^6 = 4,096 flat combinations)
    //    sharing root variable `?x`: must rewrite cleanly at DEFAULT_MAX_UNION = 1,024.
    let mut ttl = heterogeneous_shared_root_ttl(6, 4);
    ttl.push_str(
        "ex:win1 a ex:A0 ; ex:pf1 ex:o1 ; ex:pd3_0 \"5.0\"^^xsd:decimal ; \
         ex:pf4 ex:o4 ; ex:pd5_0 \"7\"^^xsd:int .\n\
         ex:s2 ex:pr2 ex:win1 .\n\
         ex:lose_frac a ex:A0 ; ex:pf1 ex:o1 ; ex:pd3_0 \"5.5\"^^xsd:decimal ; \
         ex:pf4 ex:o4 ; ex:pd5_0 2 .\n\
         ex:s2 ex:pr2 ex:lose_frac .\n",
    );
    let q6 =
        "SELECT ?x { ?x a ex:A0 . ?x a ex:A1 . ?x a ex:A2 . ?x a ex:A3 . ?x a ex:A4 . ?x a ex:A5 }";
    let t6 = tbox(&format!("{PREFIXES}{ttl}"));
    let rw6 = rewrite_query(
        &parse(&format!("PREFIX ex: <{EX}> {q6}")),
        &[],
        &t6,
        DEFAULT_MAX_UNION,
        None,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert!(rw6.derive.is_empty(), "must not fall back at default cap");
    assert_eq!(
        branches(&rw6),
        vec![24],
        "6 * 4 additive choices, not 4,096"
    );

    // End-to-end execution parity against flat PerfectRef (at max_union = 16,384).
    let s = test_store(&ttl);
    let factored = run_sparql(&s, q6, &ql_opts(DEFAULT_MAX_UNION));
    assert_eq!(factored.reasoning().unwrap().report.tables, 0);
    let flat = run_flat_ql(&s, q6, 16_384, vec![]);
    assert_eq!(flat.reasoning().unwrap().report.tables, 0);
    assert_eq!(sorted_rows(&factored), vec![format!("<{EX}win1>")]);
    assert_eq!(sorted_rows(&factored), sorted_rows(&flat));

    // 2. Linear growth in `k` (k = 2, 4, 6 at m = 4).
    let mut nodes_by_k = Vec::new();
    let mut branches_by_k = Vec::new();
    for k in [2usize, 4, 6] {
        let atoms: Vec<String> = (0..k).map(|i| format!("?x a ex:A{i}")).collect();
        let q = format!("PREFIX ex: <{EX}> SELECT ?x {{ {} }}", atoms.join(" . "));
        let t = tbox(&format!(
            "{PREFIXES}{}",
            heterogeneous_shared_root_ttl(k, 4)
        ));
        let rw = rewrite_query(&parse(&q), &[], &t, DEFAULT_MAX_UNION, None, &|| Ok(()))
            .unwrap()
            .unwrap();
        assert!(rw.derive.is_empty());
        branches_by_k.push(branches(&rw)[0]);
        nodes_by_k.push(query_gp_nodes(&rw.query));
    }
    assert_eq!(branches_by_k, vec![8, 16, 24], "linear in k");
    let step1 = nodes_by_k[1] - nodes_by_k[0];
    let step2 = nodes_by_k[2] - nodes_by_k[1];
    assert_eq!(
        step1, step2,
        "AST node growth must be strictly linear in k: {nodes_by_k:?}"
    );

    // 3. Linear growth in `m` (m = 2, 4, 8 at k = 4 -> flat is 16 vs 256 vs 4,096).
    let mut nodes_by_m = Vec::new();
    let mut branches_by_m = Vec::new();
    for m in [2usize, 4, 8] {
        let q = format!(
            "PREFIX ex: <{EX}> SELECT ?x {{ ?x a ex:A0 . ?x a ex:A1 . ?x a ex:A2 . ?x a ex:A3 }}"
        );
        let t = tbox(&format!(
            "{PREFIXES}{}",
            heterogeneous_shared_root_ttl(4, m)
        ));
        let rw = rewrite_query(&parse(&q), &[], &t, DEFAULT_MAX_UNION, None, &|| Ok(()))
            .unwrap()
            .unwrap();
        assert!(rw.derive.is_empty());
        branches_by_m.push(branches(&rw)[0]);
        nodes_by_m.push(query_gp_nodes(&rw.query));
    }
    assert_eq!(branches_by_m, vec![8, 16, 32], "linear in m");
    assert!(
        nodes_by_m[2] < 6 * nodes_by_m[0],
        "AST node growth must be linear in m (not m^4): {nodes_by_m:?}"
    );
}

#[test]
fn factored_overlapping_witness_twins_with_wide_independent_factor_match_flat() {
    let mut ttl = String::new();
    // Wide independent factor `ex:Wide` with 20 heterogeneous alternatives (class + fwd + inv).
    ttl.push_str(&deep_class_tree("Wide", 2, 1, 1));
    ttl.push_str(
        "ex:wDom a owl:ObjectProperty ; rdfs:domain ex:Wide .\n\
         ex:wRng a owl:ObjectProperty ; rdfs:range ex:Wide .\n",
    );
    // Coupled qualified existential & shared diamond witness on `?c`.
    ttl.push_str(&deep_prop_tree("p", 2, 1, 0));
    ttl.push_str(&deep_prop_tree("q", 2, 1, 0));
    ttl.push_str(
        "ex:Course a owl:Class . ex:Faculty a owl:Class .\n\
         ex:Faculty rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p_l1_0 ; \
             owl:someValuesFrom ex:Course ] .\n\
         ex:shared a owl:ObjectProperty ; rdfs:subPropertyOf ex:p_l1_1 , ex:q_l1_0 .\n\
         ex:Twin a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:shared ; \
             owl:someValuesFrom owl:Thing ] .\n\
         ex:ann a ex:Faculty , ex:Wide_l3_0_0_0 .\n\
         ex:bob a ex:Wide_l2_1_0 .\n\
         ex:carol a ex:Faculty .\n\
         ex:dave a ex:Faculty ; ex:wDom ex:u1 ; ex:p ex:c1 , ex:c2 .\n\
         ex:c1 a ex:Course . ex:c2 a ex:Course .\n\
         ex:twin_pos a ex:Twin ; ex:wDom ex:u2 .\n\
         ex:twin_neg a ex:Wide_l1_0 .\n\
         ex:twin_wide a ex:Twin , ex:Wide ; ex:shared ex:o1 , ex:o2 .\n",
    );
    let s = test_store(&ttl);

    for q in [
        "SELECT ?x { ?x ex:p ?c . ?c a ex:Course . ?x a ex:Wide }",
        "SELECT ?x { ?x ex:p ?y . ?x ex:q ?y . ?x a ex:Wide }",
        "ASK { ex:ann ex:p ?c . ?c a ex:Course . ex:ann a ex:Wide }",
        "ASK { ex:bob ex:p ?c . ?c a ex:Course . ex:bob a ex:Wide }",
        "ASK { ex:carol ex:p ?c . ?c a ex:Course . ex:carol a ex:Wide }",
        "ASK { ex:twin_pos ex:p ?y . ex:twin_pos ex:q ?y . ex:twin_pos a ex:Wide }",
        "ASK { ex:twin_neg ex:p ?y . ex:twin_neg ex:q ?y . ex:twin_neg a ex:Wide }",
    ] {
        let factored = run_sparql(&s, q, &ql_opts(DEFAULT_MAX_UNION));
        let flat = run_flat_ql(&s, q, 16_384, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        if q.starts_with("ASK") {
            assert_eq!(factored.boolean, flat.boolean, "{q}");
        } else {
            assert_eq!(sorted_rows(&factored), sorted_rows(&flat), "{q}");
        }
    }
    // Positive twin `ann` appears once, `dave` appears twice (suppressed unnamed row),
    // negative twins `bob` and `carol` are absent.
    let res = sorted_rows(&run_sparql(
        &s,
        "SELECT ?x { ?x ex:p ?c . ?c a ex:Course . ?x a ex:Wide }",
        &ql_opts(DEFAULT_MAX_UNION),
    ));
    assert_eq!(
        res,
        vec![
            format!("<{EX}ann>"),
            format!("<{EX}dave>"),
            format!("<{EX}dave>"),
        ]
    );
}

#[test]
fn factored_extended_datatypes_bag_semantics_and_scopes_match_flat() {
    let ttl = "@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
        @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
        ex:Aged a owl:Class . ex:Labeled a owl:Class . ex:StrOnly a owl:Class .\n\
        ex:age a owl:DatatypeProperty . ex:years a owl:DatatypeProperty ; rdfs:subPropertyOf ex:age .\n\
        ex:lbl a owl:DatatypeProperty .\n\
        [ a owl:Restriction ; owl:onProperty ex:age ; owl:someValuesFrom xsd:nonNegativeInteger ] \
            rdfs:subClassOf ex:Aged .\n\
        [ a owl:Restriction ; owl:onProperty ex:lbl ; owl:someValuesFrom rdf:PlainLiteral ] \
            rdfs:subClassOf ex:Labeled .\n\
        [ a owl:Restriction ; owl:onProperty ex:lbl ; owl:someValuesFrom xsd:string ] \
            rdfs:subClassOf ex:StrOnly .\n\
        ex:p a owl:ObjectProperty . ex:p1 a owl:ObjectProperty ; rdfs:subPropertyOf ex:p .\n\
        ex:p2 a owl:ObjectProperty ; rdfs:subPropertyOf ex:p .\n\
        ex:refl a owl:ObjectProperty , owl:ReflexiveProperty .\n\
        ex:W a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; owl:onProperty ex:p ; \
            owl:someValuesFrom owl:Thing ] .\n\
        ex:opt a owl:ObjectProperty .\n\
        ex:a ex:age \"5.0\"^^xsd:decimal ; ex:lbl \"bonjour\"@fr ; ex:p1 ex:o1 , ex:o2 ; ex:opt ex:k1 .\n\
        ex:b ex:years \"7\"^^xsd:byte ; ex:lbl \"plain\" ; a ex:W .\n\
        ex:c ex:age \"5.5\"^^xsd:decimal ; ex:lbl \"hi\"@en ; ex:p2 ex:o3 .\n\
        ex:d ex:age \"-2.0\"^^xsd:decimal ; ex:lbl 42 .\n";
    let s = test_store(ttl);

    let queries = [
        // Extended datatypes: integer-as-decimal + language-tagged strings
        "SELECT ?x { ?x a ex:Aged . ?x a ex:Labeled }",
        "SELECT ?x { ?x a ex:Aged . ?x a ex:StrOnly }",
        // Non-DISTINCT vs DISTINCT bag multiplicity
        "SELECT ?x { ?x a ex:Aged . ?x ex:p ?v }",
        "SELECT DISTINCT ?x { ?x a ex:Aged . ?x ex:p ?v }",
        // COUNT(*) vs COUNT(?v)
        "SELECT (COUNT(*) AS ?n) { ?x a ex:Aged . ?x ex:p ?v }",
        "SELECT (COUNT(?v) AS ?n) { ?x a ex:Aged . ?x ex:p ?v }",
        // OPTIONAL + BOUND
        "SELECT ?x (BOUND(?k) AS ?has) { ?x a ex:Aged . ?x a ex:Labeled OPTIONAL { ?x ex:opt ?k } }",
        // FILTER
        "SELECT ?x { ?x a ex:Aged . ?x ex:p ?v FILTER(?v != ex:o2) }",
        // Correlated EXISTS and LATERAL with reflexive Assign/LET
        "SELECT ?x { VALUES ?x { ex:a ex:b } FILTER EXISTS { ?x a ex:Aged . ?x ex:refl ex:b } }",
        "SELECT ?x { VALUES ?x { ex:a ex:b } LATERAL { ?x a ex:Aged . ?x ex:refl ex:b } }",
    ];
    for q in queries {
        let factored = run_sparql(&s, q, &ql_opts(DEFAULT_MAX_UNION));
        let flat = run_flat_ql(&s, q, 4_096, vec![]);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        assert_eq!(sorted_rows(&factored), sorted_rows(&flat), "{q}");
    }

    // Initial bindings parity
    let binding = vec![(
        "x".to_string(),
        Term::NamedNode(NamedNode::new_unchecked(format!("{EX}a"))),
    )];
    let mut opts = ql_opts(DEFAULT_MAX_UNION);
    opts.initial_bindings = binding.clone();
    let q_init = "SELECT ?x ?v { ?x a ex:Aged . ?x ex:p ?v }";
    let factored = run_sparql(&s, q_init, &opts);
    let flat = run_flat_ql(&s, q_init, 4_096, binding);
    assert_eq!(sorted_rows(&factored), sorted_rows(&flat));
    assert_eq!(sorted_rows(&factored).len(), 2);

    // Multi-graph duplicate deduplication at the BGP boundary
    let mg = sparkles_core::store::Store::in_memory(sparkles_core::store::StoreOptions::default());
    mg.load(&[sparkles_core::io::Source::from_bytes(
        format!(
            "@prefix ex: <{EX}> . @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
             @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
             ex:A a owl:Class . ex:B a owl:Class . ex:SubA rdfs:subClassOf ex:A .\n\
             ex:p a owl:ObjectProperty ; rdfs:domain ex:B .\n\
             ex:x a ex:A , ex:SubA ; ex:p ex:o .\n\
             GRAPH <{EX}g1> {{ ex:x a ex:SubA ; ex:p ex:o . ex:y a ex:A ; ex:p ex:o2 . }}\n"
        )
        .into_bytes(),
        sparkles_core::io::RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let inputs = crate::Inputs {
        data_graphs: vec![
            crate::GraphRef::Default,
            crate::GraphRef::Named(format!("{EX}g1")),
        ],
        ..crate::Inputs::default()
    };
    let r =
        crate::query::QueryReasoner::new(crate::Profile::OwlQl, &crate::Extras::default(), inputs)
            .unwrap();
    let mg_opts = sparkles_core::sparql::QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        no_cache: true,
        reasoning: Some(r.provider()),
        ..Default::default()
    };
    let q_mg = "SELECT ?s { ?s a ex:A . ?s a ex:B }";
    let got_mg = sorted_rows(&run_sparql(&mg, q_mg, &mg_opts));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            DISABLE_FACTORING.set(false);
        }
    }
    DISABLE_FACTORING.set(true);
    let _reset = Reset;
    let flat_mg = sorted_rows(&run_sparql(&mg, q_mg, &mg_opts));
    drop(_reset);
    assert_eq!(got_mg, flat_mg);
    assert_eq!(got_mg, vec![format!("<{EX}x>"), format!("<{EX}y>")]);
}

#[test]
fn factored_residual_cap_overflow_retains_sibling_bgp_and_releases_budget() {
    // Sibling BGP 1: `{ ?x a ex:Small }` (2 branches <= cap 3) -> MUST stay rewritten.
    // Sibling BGP 2: `{ ?x a ex:A0 . ?x a ex:A1 }` (8 heterogeneous alternatives > cap 3)
    //                -> MUST overflow cleanly to `derive` without losing BGP 1 or leaking credit.
    let mut ttl = heterogeneous_shared_root_ttl(2, 4);
    ttl.push_str(
        "ex:Small a owl:Class . ex:SubSmall a owl:Class ; rdfs:subClassOf ex:Small .\n\
         ex:s1 a ex:SubSmall .\n\
         ex:s2 a ex:A0 ; ex:pf1 ex:o1 .\n",
    );
    let t = tbox(&format!("{PREFIXES}{ttl}"));
    let q_text = "SELECT ?x { { ?x a ex:Small } UNION { ?x a ex:A0 . ?x a ex:A1 } }";
    let q = parse(&format!("PREFIX ex: <{EX}> {q_text}"));

    let pool = sparkles_core::sparql::pool::QueryPool::new(4 << 20);
    let guarded =
        rewrite_query_guarded_with_parent(&q, &[], &t, 3, None, Some(pool.work_parent()), &|| {
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert_eq!(branches(&guarded.rewritten), vec![2], "sibling BGP 1 kept");
    assert_eq!(guarded.rewritten.derive.len(), 1, "sibling BGP 2 derived");
    assert!(pool.granted() > 0);
    drop(guarded);
    assert_eq!(pool.granted(), 0);

    // End-to-end execution matches flat oracle.
    let s = test_store(&ttl);
    let got = run_sparql(&s, q_text, &ql_opts(3));
    let flat = run_flat_ql(&s, q_text, 4_096, vec![]);
    assert_eq!(sorted_rows(&got), sorted_rows(&flat));
    assert_eq!(
        sorted_rows(&got),
        vec![format!("<{EX}s1>"), format!("<{EX}s2>")]
    );

    // Admission refusal, mid-worklist cancellation, and panic unwind on the factored path
    // must all release 100% of budget and parent pool credit.
    let pad = "z".repeat(1024);
    let mut big_onto = format!("{PREFIXES} ex:R0 a owl:Class . ex:R1 a owl:Class . ");
    for i in 0..24 {
        big_onto.push_str(&format!(
            "ex:p{i}_{pad} a owl:ObjectProperty ; rdfs:domain ex:R0 . \
             ex:q{i}_{pad} a owl:ObjectProperty ; rdfs:domain ex:R1 . "
        ));
    }
    let big_t = tbox(&big_onto);
    let big_q = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?x {{ ?x a ex:R0 . ?x a ex:R1 }}"
    ));

    // Tight pool refusal
    let tight = sparkles_core::sparql::pool::QueryPool::new(8 * 1024);
    let err = rewrite_query_guarded_with_parent(
        &big_q,
        &[],
        &big_t,
        DEFAULT_MAX_UNION,
        None,
        Some(tight.work_parent()),
        &|| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
                kind: sparkles_core::BudgetKind::ServerMemory,
                ..
            })
        ),
        "expected ServerMemory refusal, got {err:?}"
    );
    assert_eq!(tight.granted(), 0);

    // Mid-rewrite cancellation & unwind
    struct Interrupted;
    let cancel_pool = sparkles_core::sparql::pool::QueryPool::new(4 << 20);
    for unwind in [false, true] {
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let stop = || {
            if polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2 {
                return Ok(());
            }
            if unwind {
                std::panic::panic_any(Interrupted);
            }
            Err(sparkles_core::Error::Cancelled)
        };
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rewrite_query_guarded_with_parent(
                &big_q,
                &[],
                &big_t,
                DEFAULT_MAX_UNION,
                None,
                Some(cancel_pool.work_parent()),
                &stop,
            )
        }));
        match res {
            Err(p) if unwind => assert!(p.is::<Interrupted>()),
            Ok(Err(sparkles_core::Error::Cancelled)) if !unwind => {}
            _ => panic!("expected interruption during factored rewrite"),
        }
        assert_eq!(cancel_pool.granted(), 0);
    }
}

#[test]
fn factored_unprojected_single_occurrence_class_atom_rewrites_through_existential_like_flat() {
    // Finding 1 (P0): `OneAtomMemo` must parameterize class seeds by endpoint eligibility so
    // an unprojected single-occurrence class atom (`?y a ex:B`) rewrites through the
    // auxiliary role of `ex:W ⊑ ∃ex:p.ex:B` to `W(_)` identically to flat PerfectRef.
    let ttl = "ex:W a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; \
               owl:onProperty ex:p ; owl:someValuesFrom ex:B ] .\n\
               ex:B a owl:Class . ex:p a owl:ObjectProperty .\n\
               ex:a a ex:W .\n";
    let s = test_store(ttl);
    let q = "SELECT ?x { ?x a ex:W . ?y a ex:B }";

    let factored = run_sparql(&s, q, &ql_opts(DEFAULT_MAX_UNION));
    let flat = run_flat_ql(&s, q, 4_096, vec![]);
    assert_eq!(factored.reasoning().unwrap().report.tables, 0);
    let got = sorted_rows(&factored);
    assert_eq!(got, sorted_rows(&flat));
    assert_eq!(got, vec![format!("<{EX}a>")]);

    // When a named `ex:B` witness is also present, witness suppression keeps exact parity.
    let ttl_named = format!("{ttl} ex:b a ex:B .\n");
    let s_named = test_store(&ttl_named);
    let factored_named = run_sparql(&s_named, q, &ql_opts(DEFAULT_MAX_UNION));
    let flat_named = run_flat_ql(&s_named, q, 4_096, vec![]);
    assert_eq!(factored_named.reasoning().unwrap().report.tables, 0);
    assert_eq!(sorted_rows(&factored_named), sorted_rows(&flat_named));
    assert_eq!(sorted_rows(&factored_named), vec![format!("<{EX}a>")]);

    // Coupled variant where `?y` starts with 2 occurrences (`?y a ex:B . ?y a ex:B1`) and
    // becomes single-occurrence only after `reduce` inside the coupled worklist (Step 1).
    let ttl_coupled = "ex:W a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; \
                       owl:onProperty ex:p ; owl:someValuesFrom ex:B1 ] .\n\
                       ex:B1 a owl:Class ; rdfs:subClassOf ex:B .\n\
                       ex:B a owl:Class . ex:p a owl:ObjectProperty .\n\
                       ex:a a ex:W .\n";
    let s_coupled = test_store(ttl_coupled);
    let q_coupled = "SELECT ?x { ?x a ex:W . ?y a ex:B . ?y a ex:B1 }";
    let factored_c = run_sparql(&s_coupled, q_coupled, &ql_opts(DEFAULT_MAX_UNION));
    let flat_c = run_flat_ql(&s_coupled, q_coupled, 4_096, vec![]);
    assert_eq!(factored_c.reasoning().unwrap().report.tables, 0);
    assert_eq!(sorted_rows(&factored_c), sorted_rows(&flat_c));
    assert_eq!(sorted_rows(&factored_c), vec![format!("<{EX}a>")]);
}

#[test]
fn factored_heterogeneous_lowering_places_property_functions_after_binding_unions() {
    // Finding 2 (P1): singleton property-function patterns (`?label apf:str ?x`) and
    // multi-alternative PF branches must run AFTER the heterogeneous union/factor that
    // binds `?x` (`ex:p rdfs:domain ex:A`), never in a left BGP with `?x` unbound.
    const APF_STR: &str = "http://jena.apache.org/ARQ/property#str";
    let ttl_singleton = "ex:A a owl:Class . ex:p a owl:ObjectProperty ; rdfs:domain ex:A .\n\
                         ex:a ex:p ex:o .\n";
    let s_singleton = test_store(ttl_singleton);

    let q_singleton = format!("SELECT ?label {{ ?x a ex:A . ?label <{APF_STR}> ?x }}");
    let factored = run_sparql(&s_singleton, &q_singleton, &ql_opts(DEFAULT_MAX_UNION));
    let flat = run_flat_ql(&s_singleton, &q_singleton, 4_096, vec![]);
    assert_eq!(factored.reasoning().unwrap().report.tables, 0);
    let got = sorted_rows(&factored);
    assert_eq!(got, sorted_rows(&flat));
    assert_eq!(got, vec![format!("\"{EX}a\"")]);

    // Multi-alternative PF slot alongside a heterogeneous domain union binding `?x`.
    let ttl_multi = format!(
        "ex:A a owl:Class . ex:p a owl:ObjectProperty ; rdfs:domain ex:A .\n\
         <{APF_STR}> a owl:ObjectProperty ; rdfs:subPropertyOf ex:labelProp .\n\
         ex:labelProp a owl:ObjectProperty .\n\
         ex:a ex:p ex:o .\n"
    );
    let s_multi = test_store(&ttl_multi);
    let q_multi = "SELECT ?label { ?x a ex:A . ?label ex:labelProp ?x }";
    let factored_m = run_sparql(&s_multi, q_multi, &ql_opts(DEFAULT_MAX_UNION));
    assert_eq!(factored_m.reasoning().unwrap().report.tables, 0);
    assert_eq!(sorted_rows(&factored_m), vec![format!("\"{EX}a\"")]);
}

#[test]
fn factored_max_union_counts_exact_pf_product_and_checks_cap_before_allocation() {
    // Finding 3 (P1):
    // (a) Two coupled slots each with 2 property-function alternatives emit 2 * 2 = 4
    //     branches, which MUST overflow `maxUnion = 3` (and succeed at `maxUnion = 4`).
    const APF_STR: &str = "http://jena.apache.org/ARQ/property#str";
    const APF_ASSIGN: &str = "http://jena.apache.org/ARQ/property#assign";
    const APF_SPLIT_IRI: &str = "http://jena.apache.org/ARQ/property#splitIRI";
    let ttl_small = format!(
        "{PREFIXES}\n\
         ex:p1 a owl:ObjectProperty . <{APF_STR}> a owl:ObjectProperty ; rdfs:subPropertyOf ex:p1 .\n\
         ex:p2 a owl:ObjectProperty . <{APF_ASSIGN}> a owl:ObjectProperty ; rdfs:subPropertyOf ex:p2 .\n"
    );
    let t_small = tbox(&ttl_small);
    let q_small = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?a ?b {{ ?a ex:p1 ?x . ?b ex:p2 ?x }}"
    ));

    let rw_cap3 = rewrite_query(&q_small, &[], &t_small, 3, None, &|| Ok(()))
        .unwrap()
        .unwrap();
    assert_eq!(
        rw_cap3.derive.len(),
        1,
        "2*2 = 4 emitted PF branches must overflow maxUnion=3: {:?}",
        rw_cap3.nodes
    );
    assert!(
        rw_cap3
            .warnings
            .iter()
            .any(|w| w.contains("budget.maxUnion")),
        "{:?}",
        rw_cap3.warnings
    );

    let rw_cap4 = rewrite_query(&q_small, &[], &t_small, 4, None, &|| Ok(()))
        .unwrap()
        .unwrap();
    assert!(rw_cap4.derive.is_empty(), "{:?}", rw_cap4.warnings);
    assert_eq!(branches(&rw_cap4), vec![4]);

    // (b) Large PF branch overflow under a tight memory budget MUST check `maxUnion`
    //     BEFORE reserving/allocating emitted algebra, returning `Outcome::Derive` cleanly
    //     instead of failing with `BudgetExceeded(ServerMemory)`.
    const APF_STR_SPLIT: &str = "http://jena.apache.org/ARQ/property#strSplit";
    const APF_CONCAT: &str = "http://jena.apache.org/ARQ/property#concat";
    const LIST_MEMBER: &str = "http://jena.apache.org/ARQ/list#member";
    const LIST_INDEX: &str = "http://jena.apache.org/ARQ/list#index";
    const LIST_LENGTH: &str = "http://jena.apache.org/ARQ/list#length";
    let slot_pfs = [
        [APF_STR, APF_ASSIGN],
        [APF_SPLIT_IRI, APF_STR_SPLIT],
        [APF_CONCAT, LIST_MEMBER],
        [LIST_INDEX, LIST_LENGTH],
    ];
    let pad = "p".repeat(512);
    let mut ttl_big = format!("{PREFIXES}\n");
    for (slot, pfs) in slot_pfs.iter().enumerate() {
        ttl_big.push_str(&format!("ex:slot{slot} a owl:ObjectProperty .\n"));
        for pf in pfs {
            ttl_big.push_str(&format!(
                "<{pf}> a owl:ObjectProperty ; rdfs:subPropertyOf ex:slot{slot} .\n"
            ));
        }
        for k in 0..16 {
            ttl_big.push_str(&format!(
                "ex:sub_{slot}_{k}_{pad} a owl:ObjectProperty ; rdfs:subPropertyOf ex:slot{slot} .\n"
            ));
        }
    }
    let t_big = tbox(&ttl_big);
    // 4 coupled PF slots with 3 disjoint alternatives each -> 3^4 = 81 branches, each
    // carrying wide padded VALUES tables (~3 MiB if admitted before checking maxUnion = 32).
    let q_big = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?a ?b ?c ?d \
         {{ ?a ex:slot0 ?x . ?b ex:slot1 ?x . ?c ex:slot2 ?x . ?d ex:slot3 ?x }}"
    ));

    let tight_pool = sparkles_core::sparql::pool::QueryPool::new(256 * 1024);
    let guarded = rewrite_query_guarded_with_parent(
        &q_big,
        &[],
        &t_big,
        32,
        None,
        Some(tight_pool.work_parent()),
        &|| Ok(()),
    )
    .expect("maxUnion=32 must fall back cleanly to Outcome::Derive before reserving emitted memory")
    .unwrap();
    assert_eq!(guarded.rewritten.derive.len(), 1);
    assert!(
        guarded
            .rewritten
            .warnings
            .iter()
            .any(|w| w.contains("budget.maxUnion")),
        "{:?}",
        guarded.rewritten.warnings
    );
    drop(guarded);
    assert_eq!(tight_pool.granted(), 0);

    // Confirm the same tight pool genuinely fails memory admission when maxUnion allows 81.
    let err = rewrite_query_guarded_with_parent(
        &q_big,
        &[],
        &t_big,
        128,
        None,
        Some(tight_pool.work_parent()),
        &|| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
                kind: sparkles_core::BudgetKind::ServerMemory,
                ..
            })
        ),
        "expected ServerMemory refusal at maxUnion=128, got {err:?}"
    );
    assert_eq!(tight_pool.granted(), 0);
}

#[test]
fn factored_eight_reflexive_properties_collapse_without_spurious_fallback() {
    // Finding 4 (P1): 8 reflexive properties (`ex:a ex:p_i ?x`, `?x` projected, `maxUnion = 2`)
    // must collapse to 2 minimal branches (original conjunction + empty conjunction binding
    // `?x = ex:a`) without hitting the coupled worklist ceiling and losing reflexive answers.
    let mut ttl = String::new();
    for i in 0..8 {
        ttl.push_str(&format!(
            "ex:p_{i} a owl:ObjectProperty , owl:ReflexiveProperty .\n\
             ex:a ex:p_{i} ex:b .\n"
        ));
    }
    let s = test_store(&ttl);
    let q = "SELECT ?x { \
        ex:a ex:p_0 ?x . ex:a ex:p_1 ?x . ex:a ex:p_2 ?x . ex:a ex:p_3 ?x . \
        ex:a ex:p_4 ?x . ex:a ex:p_5 ?x . ex:a ex:p_6 ?x . ex:a ex:p_7 ?x \
    }";

    let t = tbox(&format!("{PREFIXES}{ttl}"));
    let rw = rewrite_query(
        &parse(&format!("PREFIX ex: <{EX}> {q}")),
        &[],
        &t,
        2,
        None,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert!(
        rw.derive.is_empty(),
        "must not fall back: {:?}",
        rw.warnings
    );
    assert_eq!(branches(&rw), vec![2]);

    let factored = run_sparql(&s, q, &ql_opts(2));
    let flat = run_flat_ql(&s, q, 4_096, vec![]);
    assert_eq!(factored.reasoning().unwrap().report.tables, 0);
    let got = sorted_rows(&factored);
    assert_eq!(got, sorted_rows(&flat));
    assert_eq!(got, vec![format!("<{EX}a>"), format!("<{EX}b>")]);

    // Also verify the 2-variable 8-reflexive-property conjunction under `maxUnion = 2`.
    let q_vars = "SELECT ?x ?y { \
        ?x ex:p_0 ?y . ?x ex:p_1 ?y . ?x ex:p_2 ?y . ?x ex:p_3 ?y . \
        ?x ex:p_4 ?y . ?x ex:p_5 ?y . ?x ex:p_6 ?y . ?x ex:p_7 ?y \
    }";
    let factored_v = run_sparql(&s, q_vars, &ql_opts(2));
    let flat_v = run_flat_ql(&s, q_vars, 4_096, vec![]);
    assert_eq!(factored_v.reasoning().unwrap().report.tables, 0);
    assert_eq!(sorted_rows(&factored_v), sorted_rows(&flat_v));
}

#[test]
fn factored_borrows_reducer_slots_and_moves_original_groups() {
    // Finding 5 (P1):
    // (a) Tight-budget admission on the coupled reducer path (`factored.rs:1445`): two
    //     coupled slots sharing a non-distinguished variable with wide shared closures.
    let mut ttl_red =
        format!("{PREFIXES}\n ex:P a owl:ObjectProperty . ex:Q a owl:ObjectProperty .\n");
    for i in 0..256 {
        ttl_red.push_str(&format!(
            "ex:r{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:P , ex:Q .\n"
        ));
    }
    let t_red = tbox(&ttl_red);
    let q_red = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?x {{ ?x ex:P ?y . ?x ex:Q ?y }}"
    ));
    let big_pool = sparkles_core::sparql::pool::QueryPool::new(16 << 20);
    let ok_red = rewrite_query_guarded_with_parent(
        &q_red,
        &[],
        &t_red,
        DEFAULT_MAX_UNION,
        None,
        Some(big_pool.work_parent()),
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    let red_emitted = big_pool.granted();
    assert!(red_emitted > 0);
    drop(ok_red);
    assert_eq!(big_pool.granted(), 0);

    // Sweeping tight pools below peak saturation memory (including reduction scratch)
    // must cleanly refuse with `ServerMemory` and release 100% of credit.
    for cap in [8 * 1024, 16 * 1024, 24 * 1024, 32 * 1024] {
        let p = sparkles_core::sparql::pool::QueryPool::new(cap);
        match rewrite_query_guarded_with_parent(
            &q_red,
            &[],
            &t_red,
            DEFAULT_MAX_UNION,
            None,
            Some(p.work_parent()),
            &|| Ok(()),
        ) {
            Err(sparkles_core::Error::BudgetExceeded(sparkles_core::Budget {
                kind: sparkles_core::BudgetKind::ServerMemory,
                ..
            })) => {}
            Ok(Some(g)) => drop(g),
            other => panic!("unexpected result at cap {cap}: {other:?}"),
        }
        assert_eq!(p.granted(), 0, "leaked pool credit at cap {cap}");
    }

    // With long names a second copy of the original groups would
    // dominate the temporary memory of the witness suppression step.
    let pad = "w".repeat(512);
    let mut ttl_ws = format!(
        "{PREFIXES}\n\
         ex:A a owl:Class . ex:B a owl:Class . ex:p a owl:ObjectProperty .\n\
         ex:W a owl:Class ; rdfs:subClassOf [ a owl:Restriction ; \
           owl:onProperty ex:p ; owl:someValuesFrom ex:B ] .\n"
    );
    for i in 0..48 {
        ttl_ws.push_str(&format!(
            "ex:bsub_{i}_{pad} a owl:Class ; rdfs:subClassOf ex:B .\n\
             ex:wsub_{i}_{pad} a owl:Class ; rdfs:subClassOf ex:W .\n"
        ));
    }
    let t_ws = tbox(&ttl_ws);
    // Component `[1]` (`?y a ex:B`) has 2 mask groups: mask `[]` (`W` + 48 subclasses) and
    // mask `[y]` (`B` + 48 subclasses + `p(_, ?y)`), triggering witness suppression.
    let q_ws = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?x {{ ?x a ex:A . ?y a ex:B }}"
    ));
    // Use a 1 MiB finite limit so `Budget`'s step granularity is ~64 B (not 16 KiB),
    // giving exact peak vs final emitted measurements.
    let measure_budget = crate::budget::Budget::new(Some(1 << 20));
    let guarded_ws = rewrite_query_in_budget(
        &q_ws,
        &[],
        &t_ws,
        DEFAULT_MAX_UNION,
        &measure_budget,
        &|| Ok(()),
    )
    .unwrap()
    .unwrap();
    let peak = measure_budget.peak();
    let final_emitted = measure_budget.used();
    assert!(
        final_emitted > 40 * 1024,
        "expected sizeable emitted algebra, got {final_emitted}"
    );
    eprintln!("QL witness rewrite peak {peak}, retained {final_emitted}");
    assert!(
        peak < final_emitted + 40 * 1024,
        "originals cloned: {peak} vs {final_emitted}"
    );
    drop(guarded_ws);
    assert_eq!(measure_budget.used(), 0);
    let tight_cap = final_emitted / 2;
    let tight_ws = sparkles_core::sparql::pool::QueryPool::new(16 << 20);
    let err = rewrite_query_guarded_with_parent(
        &q_ws,
        &[],
        &t_ws,
        DEFAULT_MAX_UNION,
        Some(tight_cap as u64),
        Some(tight_ws.work_parent()),
        &|| Ok(()),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("memory limit"),
        "expected memory-limit refusal before retaining emitted branches (final={final_emitted}, peak={peak}, cap={tight_cap}), got {err:?}"
    );
    assert_eq!(tight_ws.granted(), 0);
}

#[test]
fn factored_wide_values_estimation_and_construction_poll_cancellation() {
    // Finding 6 (P1): wide `VALUES` byte estimation, snapshot row estimation, and
    // `values_gp` construction must each poll `stop` periodically (every 256 entries).
    let mut ttl = String::from("ex:BigClass a owl:Class . ex:Other a owl:Class .\n");
    for i in 0..1024 {
        ttl.push_str(&format!(
            "ex:Sub_{i} a owl:Class ; rdfs:subClassOf ex:BigClass .\n"
        ));
    }
    ttl.push_str("ex:s1 a ex:Sub_0 , ex:Other .\n");
    let s = test_store(&ttl);
    let snap = s.snapshot();
    let t = tbox(&format!("{PREFIXES}{ttl}"));
    // 2-atom BGP enters `rewrite_bgp_factored` directly with a 1,025-entry VALUES table.
    let q = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?x {{ ?x a ex:BigClass . ?x a ex:Other }}"
    ));

    let total_polls = std::sync::atomic::AtomicUsize::new(0);
    let pool = sparkles_core::sparql::pool::QueryPool::new(16 << 20);
    let budget = crate::budget::Budget::with_parent(None, Some(pool.work_parent()));
    let ok = rewrite_query_in_budget_with_extensions(
        &q,
        &[],
        &t,
        &[],
        DEFAULT_MAX_UNION,
        &budget,
        None,
        Some(snap.as_ref()),
        &|| {
            total_polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        },
    )
    .unwrap()
    .unwrap();
    let polls = total_polls.load(std::sync::atomic::Ordering::Relaxed);
    drop(ok);
    drop(budget);
    assert_eq!(pool.granted(), 0);
    // 1,025 entries polled every 256 entries across OneAtomMemo, expand_atom,
    // saturate_independent_factor, count_slot_units, ChoiceShapes::of, estimate_bytes,
    // estimate_rows, and values_gp must produce at least 30 polls (including >= 12 during
    // lowering's estimate_bytes + estimate_rows + values_gp).
    assert!(
        polls >= 30,
        "expected frequent stop polls across wide VALUES lowering, got {polls}"
    );

    // Cancel late in lowering (hitting `estimate_bytes`, `estimate_rows`, and `values_gp`),
    // verifying clean `Cancelled` error and zero leaked pool credit at every point.
    for offset in [1usize, 2, 4, 6, 8, 10, 12] {
        let limit = polls.saturating_sub(offset);
        let count = std::sync::atomic::AtomicUsize::new(0);
        let cancel_pool = sparkles_core::sparql::pool::QueryPool::new(16 << 20);
        let cancel_budget =
            crate::budget::Budget::with_parent(None, Some(cancel_pool.work_parent()));
        let res = rewrite_query_in_budget_with_extensions(
            &q,
            &[],
            &t,
            &[],
            DEFAULT_MAX_UNION,
            &cancel_budget,
            None,
            Some(snap.as_ref()),
            &|| {
                if count.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= limit {
                    return Err(sparkles_core::Error::Cancelled);
                }
                Ok(())
            },
        );
        assert!(
            matches!(res, Err(sparkles_core::Error::Cancelled)),
            "expected Cancelled at poll {limit}/{polls}, got {res:?}"
        );
        drop(cancel_budget);
        assert_eq!(
            cancel_pool.granted(),
            0,
            "leaked pool credit on cancellation at poll {limit}/{polls}"
        );
    }
}

#[test]
fn factored_witness_suppression_copy_cap_sums_conj_units_by_mask() {
    // P1-1 (r2): witness-suppression copy preflight must sum `conj_units` per bound-variable
    // mask before checking `maxUnion` (not add `1` per wider `FConj`).
    // Here `SELECT ?z { ?x ex:p1 ?z . ?y ex:p2 ?z }` has 4 masks emitting 1, 2, 2, and 4
    // branch units (9 total emitted units), requiring (2 + 2 + 4) + 4 + 4 = 16 copied units
    // across strict-superset anti-joins. `maxUnion = 9` (and `15`) must cleanly overflow to
    // `Outcome::Derive`, while `maxUnion = 16` admits all 9 emitted units.
    const APF_STR: &str = "http://jena.apache.org/ARQ/property#str";
    const APF_ASSIGN: &str = "http://jena.apache.org/ARQ/property#assign";
    let ttl = format!(
        "{PREFIXES}\n\
         ex:p1 a owl:ObjectProperty .\n\
         <{APF_STR}> a owl:ObjectProperty ; rdfs:subPropertyOf ex:p1 .\n\
         ex:C1 a owl:Class ; rdfs:subClassOf [ a owl:Restriction ;\n\
             owl:onProperty [ owl:inverseOf ex:p1 ] ; owl:someValuesFrom owl:Thing ] .\n\
         ex:p2 a owl:ObjectProperty .\n\
         <{APF_ASSIGN}> a owl:ObjectProperty ; rdfs:subPropertyOf ex:p2 .\n\
         ex:C2 a owl:Class ; rdfs:subClassOf [ a owl:Restriction ;\n\
             owl:onProperty [ owl:inverseOf ex:p2 ] ; owl:someValuesFrom owl:Thing ] .\n"
    );
    let t = tbox(&ttl);
    let q = parse(&format!(
        "PREFIX ex: <{EX}> SELECT ?z {{ ?x ex:p1 ?z . ?y ex:p2 ?z }}"
    ));

    let pool = sparkles_core::sparql::pool::QueryPool::new(4 << 20);
    for cap in [9usize, 15] {
        let guarded = rewrite_query_guarded_with_parent(
            &q,
            &[],
            &t,
            cap,
            None,
            Some(pool.work_parent()),
            &|| Ok(()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            guarded.rewritten.derive.len(),
            1,
            "16 witness-suppression copied units must overflow maxUnion={cap}: {:?}",
            guarded.rewritten.nodes
        );
        assert!(
            guarded
                .rewritten
                .warnings
                .iter()
                .any(|w| w.contains("16 copies") && w.contains("budget.maxUnion")),
            "expected 16-copy budget.maxUnion overflow warning at cap={cap}: {:?}",
            guarded.rewritten.warnings
        );
        drop(guarded);
        assert_eq!(pool.granted(), 0, "leaked pool credit at cap={cap}");
    }

    let rw_cap16 = rewrite_query(&q, &[], &t, 16, None, &|| Ok(()))
        .unwrap()
        .unwrap();
    assert!(
        rw_cap16.derive.is_empty(),
        "maxUnion=16 must admit 9 emitted units / 16 copied units: {:?}",
        rw_cap16.warnings
    );
    assert_eq!(branches(&rw_cap16), vec![9]);
}

#[test]
fn factored_property_function_with_named_reasoning_graphs_matches_flat() {
    // P1-2 (r2): when named reasoning graphs are configured, property-function patterns
    // must NOT be wrapped in a `read_in` `UNION` whose arms are planned independently of
    // preceding bindings (`plan.rs:2000`), losing bound inputs such as `?x` in `apf:str`.
    const APF_STR: &str = "http://jena.apache.org/ARQ/property#str";
    let store =
        sparkles_core::store::Store::in_memory(sparkles_core::store::StoreOptions::default());
    store
        .load(&[sparkles_core::io::Source::from_bytes(
            format!(
                "@prefix ex: <{EX}> .\n\
                 @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
                 @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
                 ex:A a owl:Class .\n\
                 ex:p a owl:ObjectProperty ; rdfs:domain ex:A .\n\
                 ex:labelProp a owl:ObjectProperty .\n\
                 <{APF_STR}> a owl:ObjectProperty ; rdfs:subPropertyOf ex:labelProp .\n\
                 ex:a ex:p ex:o .\n\
                 GRAPH <{EX}g1> {{ ex:b ex:p ex:o2 . }}\n"
            )
            .into_bytes(),
            sparkles_core::io::RdfFormat::TriG,
            None,
        )])
        .unwrap();

    let inputs = crate::Inputs {
        data_graphs: vec![
            crate::GraphRef::Default,
            crate::GraphRef::Named(format!("{EX}g1")),
        ],
        ..crate::Inputs::default()
    };
    let r =
        crate::query::QueryReasoner::new(crate::Profile::OwlQl, &crate::Extras::default(), inputs)
            .unwrap();
    let opts = sparkles_core::sparql::QueryOptions {
        prefixes: vec![("ex".into(), EX.into())],
        no_cache: true,
        reasoning: Some(r.provider()),
        ..Default::default()
    };

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            DISABLE_FACTORING.set(false);
        }
    }

    for q in [
        format!("SELECT ?label {{ ?x a ex:A . ?label <{APF_STR}> ?x }}"),
        "SELECT ?label { ?x a ex:A . ?label ex:labelProp ?x }".to_string(),
    ] {
        let factored = run_sparql(&store, &q, &opts);
        assert_eq!(factored.reasoning().unwrap().report.tables, 0, "{q}");
        let got = sorted_rows(&factored);

        DISABLE_FACTORING.set(true);
        let _reset = Reset;
        let flat = run_sparql(&store, &q, &opts);
        drop(_reset);
        assert_eq!(flat.reasoning().unwrap().report.tables, 0, "{q}");
        let want = sorted_rows(&flat);

        assert_eq!(got, want, "{q}");
        assert_eq!(got, vec![format!("\"{EX}a\""), format!("\"{EX}b\"")], "{q}");
    }
}

#[test]
fn recovered_subproperty_pays_for_both_symbol_copies() {
    let mut ontology = sparkles_owl::read::Ontology::default();
    ontology.triples.push(oxrdf::Triple::new(
        NamedNode::new_unchecked(format!("urn:p{}", "a".repeat(4096))),
        NamedNode::new_unchecked(RDFS_SUB_PROPERTY_OF),
        NamedNode::new_unchecked(format!("urn:q{}", "b".repeat(4096))),
    ));
    ontology.unmapped.push(0);
    let tight = crate::budget::Budget::new(Some(256));
    let error = Tbox::from_ontology_checked_with_budget(&ontology, &tight, &|| Ok(())).unwrap_err();
    assert!(error.is::<crate::MemoryLimitExceeded>(), "{error:#}");
    assert_eq!(tight.used(), 0);
    let budget = crate::budget::Budget::new(None);
    let t = Tbox::from_ontology_checked_with_budget(&ontology, &budget, &|| Ok(())).unwrap();
    assert_eq!((t.untyped, t.unmapped, t.roles.len()), (1, 0, 1));
    assert!(budget.used() >= 4 * 4096);
    drop(t);
    assert_eq!(budget.used(), 0);
}

#[test]
fn disjoint_subclass_accounting_is_linear_and_polled() {
    use sparkles_owl::model::{Axiom, Class};
    let run = |n| {
        let mut ontology = sparkles_owl::read::Ontology::default();
        for i in 0..n {
            ontology.axioms.insert(
                Axiom::sub_class_of(
                    Class::new(format!("urn:a{i}")),
                    Class::new(format!("urn:b{i}")),
                ),
                Vec::new(),
            );
        }
        let budget = crate::budget::Budget::new(None);
        BUILD_VISITS.set(0);
        let previous = std::cell::Cell::new(0);
        let t = Tbox::from_ontology_checked_with_budget(&ontology, &budget, &|| {
            let visits = BUILD_VISITS.get();
            assert!(visits - previous.replace(visits) <= 32);
            Ok(())
        })
        .unwrap();
        assert_eq!(t.concepts.len(), n);
        let visits = BUILD_VISITS.get();
        assert!(visits >= 3 * n && visits <= 12 * n);
        visits
    };
    assert_eq!(run(1024), 2 * run(512));
}

#[test]
fn datatype_closure_admits_and_polls_inside_the_nested_walk() {
    fn fixture() -> Tbox {
        let mut t = Tbox {
            names: vec![Some(format!("{XSD}integer")), Some(format!("{XSD}int"))],
            ..Default::default()
        };
        t.concepts
            .insert(Basic::Class(2), vec![Basic::DataExists(3, 0)]);
        for p in 4..68 {
            t.concepts
                .insert(Basic::DataExists(p, 1), vec![Basic::Class(2)]);
        }
        t
    }
    let run = |t: &mut Tbox, limit, stop: &dyn Fn() -> anyhow::Result<()>| {
        let budget = crate::budget::Budget::new(limit);
        t.close_datatypes_polled(&mut BuildControl {
            held: Some(crate::budget::Held::new(&budget)),
            steps: 0,
            stop,
            map_oom: &anyhow::Error::from,
        })
    };
    let mut t = fixture();
    run(&mut t, None, &|| Ok(())).unwrap();
    assert_eq!(t.narrower.len(), 64);
    let mut t = fixture();
    let err = run(&mut t, Some(6144), &|| Ok(())).unwrap_err();
    assert!(err.is::<crate::MemoryLimitExceeded>(), "{err:#}");
    assert!(!t.narrower.is_empty() && t.narrower.len() < 64);
    let mut t = fixture();
    let polls = std::cell::Cell::new(0);
    let err = run(&mut t, None, &|| {
        polls.set(polls.get() + 1);
        anyhow::ensure!(polls.get() < 5, "inside closure");
        Ok(())
    })
    .unwrap_err();
    assert_eq!(err.to_string(), "inside closure");
    assert!(!t.narrower.is_empty() && t.narrower.len() < 64);
}

#[test]
fn wide_axiom_streams_grammar_entities_and_capped_diagnostics() {
    use sparkles_owl::model::{Axiom, Class};
    for invalid in [false, true] {
        let mut ontology = sparkles_owl::read::Ontology::default();
        let ax = Axiom::disjoint_classes((0..4096).map(|i| {
            let class = Ce::Class(Class::new(format!("urn:c{i}")));
            if invalid {
                Ce::ObjectComplementOf(Box::new(class))
            } else {
                class
            }
        }));
        ontology.axioms.insert(ax, Vec::new());
        let budget = crate::budget::Budget::new(Some(256));
        let (result, peak) = crate::alloc_probe::peak_of(|| {
            Tbox::from_ontology_checked_with_budget(&ontology, &budget, &|| Ok(()))
        });
        assert!(peak <= 256, "uncontrolled signature or diagnostics: {peak}");
        if invalid {
            assert!(result.unwrap_err().is::<crate::MemoryLimitExceeded>());
        } else {
            let t = result.unwrap();
            assert_eq!(t.axioms, 1);
            drop(t);
        }
        assert_eq!(budget.used(), 0);

        let budget = crate::budget::Budget::new(Some(16 << 10));
        BUILD_VISITS.set(0);
        let err = Tbox::from_ontology_checked_with_budget(&ontology, &budget, &|| {
            anyhow::ensure!(BUILD_VISITS.get() < 32, "operand");
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "operand");
        assert_eq!(BUILD_VISITS.get(), 32);
        assert_eq!(budget.used(), 0);
        let (t, peak) = crate::alloc_probe::peak_of(|| {
            Tbox::from_ontology_checked_with_budget(&ontology, &budget, &|| Ok(())).unwrap()
        });
        assert!(peak < 16 << 10);
        assert_eq!(t.outside_count, usize::from(invalid));
        assert_eq!(t.outside.len(), if invalid { MAX_LISTED } else { 0 });
        drop(t);
        assert_eq!(budget.used(), 0);

        let mut events = 0;
        let ax = ontology.axioms.keys().next().unwrap();
        let err = sparkles_owl::profiles::visit_rl_axiom(ax, &mut |_| {
            events += 1;
            if events == 32 {
                Err("rl operand")
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(err, "rl operand");
        if !invalid {
            let mut work = BuildControl {
                held: Some(crate::budget::Held::new(&budget)),
                steps: 0,
                stop: &|| Err("rendering"),
                map_oom: &|_| "unexpected refusal",
            };
            assert_eq!(work.unused_text(&ax.kind), Err("rendering"));
            assert_eq!(work.steps, 32);
            assert_eq!(budget.used(), 0);
            let result = sparkles_owl::profiles::ql_global_violation(
                &ontology,
                || Err("global operand"),
                |_| Ok(()),
            );
            assert_eq!(result, Err("global operand"));
            let (bad, peak) = crate::alloc_probe::peak_of(|| {
                sparkles_owl::profiles::ql_global_violation(
                    &ontology,
                    || Ok::<_, ()>(()),
                    |_| Ok(()),
                )
                .unwrap()
            });
            assert!(!bad);
            assert!(peak < 16 << 10, "global signature allocated {peak}");
        }
    }
}

#[test]
fn cold_selected_ql_refuses_before_decoding_large_structural_terms() {
    use sparkles_core::id::Tag;
    use sparkles_core::sparql::pool::QueryPool;
    use sparkles_core::sparql::reasoning::SessionRequest;
    let store = test_store("ex:A a owl:Class .");
    let iri = format!("urn:large:{}", "z".repeat(1 << 20));
    sparkles_core::sparql::update::update(
        &store,
        &format!("INSERT DATA {{ <{iri}> <{RDFS_SUB_CLASS_OF}> <{EX}A> }}"),
        &Default::default(),
    )
    .unwrap();
    let ql = crate::query::QueryReasoner::new(
        crate::Profile::OwlQl,
        &crate::Extras::default(),
        Inputs::default(),
    )
    .unwrap();
    let pool = QueryPool::new(64 << 20);
    for tag in [Tag::Delta, Tag::Vocab] {
        if tag == Tag::Vocab {
            store.compact().unwrap();
        }
        let snap = store.snapshot();
        assert_eq!(snap.lookup_iri(&iri).unwrap().tag(), tag);
        let req = SessionRequest {
            snap,
            readable: None,
            stop: Arc::new(|| Ok(())),
            max_memory: Some(768 << 10),
            no_cache: true,
            memory_parent: Some(pool.work_parent()),
        };
        let (result, _, largest) =
            crate::alloc_probe::peak_and_largest_of(|| ql.owl_ql_tbox_guarded(&req));
        assert!(matches!(result, Err(sparkles_core::Error::Component(e))
            if e.code == crate::query::BUDGET_CODE));
        assert!(
            largest < iri.len(),
            "allocated {largest} before term admission"
        );
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn cold_selected_ql_polls_construction_and_keeps_the_build_credit() {
    use sparkles_core::sparql::pool::QueryPool;
    let store = test_store("ex:A a owl:Class .");
    let mut ttl = String::new();
    for i in 0..128 {
        use std::fmt::Write;
        write!(
            ttl,
            "<urn:c{i}> a <{OWL}Class> ; <{RDFS_SUB_CLASS_OF}> <{EX}A> . "
        )
        .unwrap();
    }
    store
        .load(&[sparkles_core::io::Source::from_bytes(
            ttl.into_bytes(),
            sparkles_core::io::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let ql = crate::query::QueryReasoner::new(
        crate::Profile::OwlQl,
        &crate::Extras::default(),
        Inputs::default(),
    )
    .unwrap();
    let pool = QueryPool::new(32 << 20);
    let mut read = SessionRead {
        snap: store.snapshot(),
        readable: None,
        stop: Arc::new(|| {
            if BUILD_VISITS.get() >= 32 {
                Err(sparkles_core::Error::Cancelled)
            } else {
                Ok(())
            }
        }),
        max_memory: Some(16 << 20),
        no_cache: true,
        memory_parent: Some(pool.work_parent()),
    };
    BUILD_VISITS.set(0);
    assert!(matches!(
        ql.owl_ql_tbox_for_read(&read),
        Err(sparkles_core::Error::Cancelled)
    ));
    assert_eq!(BUILD_VISITS.get(), 32);
    assert_eq!(pool.granted(), 0);

    read.stop = Arc::new(|| Ok(()));
    RESIZED_TABLE.set((0, 0, 0));
    let tbox = ql.owl_ql_tbox_for_read(&read).unwrap().unwrap();
    let (old, new, charged) = RESIZED_TABLE.get();
    assert!(old > 0 && charged > new);
    assert!(tbox.lookup("urn:c127").is_some());
    assert!(pool.granted() >= tbox._held.bytes() as u64);
    assert!(tbox._held.bytes() > 0);
    drop(tbox);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn table_growth_keeps_old_credit_until_physical_reserve_returns() {
    use sparkles_budget::sizes::{table_bytes_for, table_grown};
    use std::sync::atomic::{AtomicBool, Ordering};
    type Entry = (String, u32);
    let released = Arc::new(AtomicBool::new(false));
    let observed = released.clone();
    let parent = sparkles_budget::MemoryDomain::unpooled().parent(
        |_| Ok(()),
        move |bytes| {
            if bytes > 1 << 20 && RESIZED_TABLE.get().0 >= 32_768 {
                observed.store(true, Ordering::SeqCst);
            }
        },
    );
    let budget = crate::budget::Budget::with_parent(None, Some(parent));
    let mut builder = TboxBuilder {
        t: Tbox::default(),
        work: BuildControl {
            held: Some(crate::budget::Held::new(&budget)),
            steps: 0,
            stop: &|| Ok::<_, anyhow::Error>(()),
            map_oom: &anyhow::Error::from,
        },
    };
    while builder.t.index.capacity() < 32_768 || builder.t.index.len() < builder.t.index.capacity()
    {
        let n = builder.t.index.len();
        builder.sym(&format!("urn:s{n}")).unwrap();
    }
    while builder.t.names.len() < builder.t.names.capacity() {
        builder.fresh().unwrap();
    }
    let old = builder.t.index.capacity();
    let next = table_bytes_for::<Entry>(table_grown(old, old, 1));
    assert!(table_bytes_for::<Entry>(old) > (1 << 20) + (64 << 10));
    let before = builder.work.held.as_ref().unwrap().bytes();
    RESIZED_TABLE.set((0, 0, 0));
    released.store(false, Ordering::SeqCst);
    let name = "urn:last";
    builder.sym(name).unwrap();
    assert_eq!(
        RESIZED_TABLE.get(),
        (old, next, before + 2 * name.len() + next)
    );
    assert_eq!(table_bytes_for::<Entry>(builder.t.index.capacity()), next);
    assert!(released.load(Ordering::SeqCst));
    drop(builder);
    assert_eq!(budget.used(), 0);

    let pool = sparkles_core::sparql::pool::QueryPool::new(256);
    let budget = crate::budget::Budget::with_parent(None, Some(pool.work_parent()));
    let mut builder = TboxBuilder {
        t: Tbox::default(),
        work: BuildControl {
            held: Some(crate::budget::Held::new(&budget)),
            steps: 0,
            stop: &|| Ok::<_, anyhow::Error>(()),
            map_oom: &anyhow::Error::from,
        },
    };
    for name in ["a", "b", "c"] {
        builder.sym(name).unwrap();
    }
    builder.fresh().unwrap();
    let old = builder.t.index.capacity();
    assert!(builder.sym("d").is_err());
    assert_eq!(builder.t.index.capacity(), old);
    drop(builder);
    drop(budget);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn ql_global_admits_and_polls_xml_literal_scratch() {
    use sparkles_owl::model::{
        Annotation, AnnotationProperty, AnnotationValue, Axiom, Class, Literal,
    };
    use sparkles_owl::profiles::{
        Profile, ql_global_violation_with_scratch, visit_violations_polled,
    };
    use std::fmt::Write;
    let mut xml = String::from("<a");
    for i in 0..4096 {
        write!(xml, " a{i:04}=\"v\"").unwrap();
    }
    xml.push_str("></a>");
    let typed = |value| {
        Annotation::new(
            AnnotationProperty::new(sparkles_owl::vocab::RDFS_COMMENT),
            AnnotationValue::Literal(Literal::typed(value, sparkles_owl::vocab::RDF_XML_LITERAL)),
        )
    };
    let mut o = sparkles_owl::read::Ontology::default();
    o.header.annotations.insert(typed(xml.clone()));
    let mut outer = Annotation::comment("wrapper");
    outer.annotations.insert(typed(xml));
    o.axioms.insert(
        Axiom::sub_class_of(Class::new("urn:a"), Class::new("urn:b")).annotated(outer),
        Vec::new(),
    );

    let tiny = crate::budget::Budget::new(Some(4096));
    let (refused, _, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        ql_global_violation_with_scratch(
            &o,
            || Ok(()),
            |_| Ok(()),
            |n| crate::budget::Held::try_new_exact(&tiny, n),
        )
    });
    assert!(matches!(
        refused,
        Err(crate::budget::BudgetFailure::Local(_))
    ));
    assert!(largest < 4096, "XML allocated {largest} before admission");
    assert_eq!(tiny.used(), 0);

    let budget = crate::budget::Budget::new(Some(16 << 20));
    let mut admissions = 0;
    let mut legacy_bad = false;
    visit_violations_polled(
        &o,
        Profile::Ql,
        || Ok::<_, ()>(()),
        |rule, axiom, _| {
            legacy_bad |= rule != "OWL 2 Mapping to RDF Graphs §3.1.2"
                && !(rule == "OWL 2 Structural Specification §5.8.1" && axiom.is_some());
            Ok(true)
        },
    )
    .unwrap();
    let bad = ql_global_violation_with_scratch(
        &o,
        || Ok(()),
        |_| Ok(()),
        |n| {
            assert_eq!(
                budget.used(),
                0,
                "the previous literal's scratch must have dropped"
            );
            admissions += 1;
            crate::budget::Held::try_new_exact(&budget, n)
        },
    )
    .unwrap();
    assert!(!bad);
    assert_eq!(bad, legacy_bad);
    assert_eq!(admissions, 2);
    assert_eq!(budget.used(), 0);

    let mut parse_checks = 0;
    let err = ql_global_violation_with_scratch(
        &o,
        || {
            if budget.used() > 0 {
                parse_checks += 1;
                anyhow::ensure!(parse_checks < 2, "inside XML");
            }
            Ok(())
        },
        |_| Ok(()),
        |n| crate::budget::Held::try_new_exact(&budget, n).map_err(anyhow::Error::from),
    );
    assert_eq!(err.unwrap_err().to_string(), "inside XML");
    assert_eq!(parse_checks, 2);
    assert_eq!(budget.used(), 0);

    o.header.annotations.clear();
    o.header.annotations.insert(typed("<a/>".to_owned()));
    assert!(
        ql_global_violation_with_scratch(
            &o,
            || Ok(()),
            |_| Ok(()),
            |n| crate::budget::Held::try_new_exact(&budget, n),
        )
        .unwrap()
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn shared_rewrite_work_and_memory_against_flat() {
    let mut schema = format!("{PREFIXES} ex:A a owl:Class . ex:B a owl:Class . ");
    for i in 0..12 {
        schema += &format!(
            "ex:A{i} a owl:Class ; rdfs:subClassOf ex:A . ex:B{i} a owl:Class ; rdfs:subClassOf ex:B . "
        );
    }
    let t = tbox(&schema);
    let measure = |body: &str, flat, max| {
        let query = parse(&format!("PREFIX ex: <{EX}> SELECT * WHERE {{ {body} }}"));
        let budget = crate::budget::Budget::new(Some(16 << 20));
        let old = DISABLE_FACTORING.replace(flat);
        let result = rewrite_query_in_budget(&query, &[], &t, max, &budget, &|| Ok(()));
        DISABLE_FACTORING.set(old);
        let guarded = result.unwrap().unwrap();
        let result = (
            branches(&guarded.rewritten),
            budget.peak(),
            budget.used(),
            guarded.rewritten.derive.len(),
        );
        drop(guarded);
        assert_eq!(budget.used(), 0);
        result
    };
    for (body, flat_count) in [("?x a ex:A", 13), ("?x a ex:A . ?y a ex:B", 169)] {
        let flat = measure(body, true, 1024);
        let factored = measure(body, false, 1);
        eprintln!(
            "QL {body} flat {flat:?}, shared {factored:?} (branches, peak, retained, fallback)"
        );
        assert_eq!(flat.0, vec![flat_count]);
        assert_eq!(factored.0, vec![1]);
        assert_eq!(factored.3, 0);
        assert!(factored.2 < flat.2);
        assert_eq!(measure(body, true, 1).3, 1);
    }
}

#[test]
fn ql_followup_work_against_unfactored_answers() {
    let mut schema = String::from(
        "ex:A a owl:Class . ex:B a owl:Class . ex:P a owl:ObjectProperty . ex:Q a owl:ObjectProperty . ",
    );
    for i in 0..8 {
        schema.push_str(&format!(
            "ex:A{i} rdfs:subClassOf ex:A . ex:B{i} rdfs:subClassOf ex:B .
            ex:r{i} a owl:ObjectProperty ; rdfs:subPropertyOf ex:P, ex:Q . "
        ));
    }
    schema.push_str("ex:s a ex:A1, ex:A2, ex:B3 ; ex:r2 ex:o, ex:o2 . ex:t a ex:A0 ; ex:P ex:one ; ex:Q ex:two .");
    let t = tbox(&format!("{PREFIXES}{schema}"));
    let s = test_store(&schema);
    for (case, text, cap) in [
        (
            "slot pruning",
            "SELECT ?x { ?x ex:P ?y . ?x ex:Q ?y }",
            1024,
        ),
        ("single-atom overflow", "SELECT ?x { ?x a ex:A }", 1),
        (
            "reconstruction sharing",
            "SELECT ?x { ?x a ex:A . ?x a ex:B }",
            1024,
        ),
    ] {
        let expected = sorted_rows(&run_flat_ql(&s, text, 4096, vec![]));
        let got = sorted_rows(&run_sparql(&s, text, &ql_opts(cap)));
        assert!(!expected.is_empty());
        assert_eq!(expected, got, "{case}");
        let query = parse(&format!("PREFIX ex: <{EX}> {text}"));
        let measure = |flat, limit| {
            let budget = crate::budget::Budget::new(Some(16 << 20));
            let old = DISABLE_FACTORING.replace(flat);
            let result = rewrite_query_in_budget(&query, &[], &t, limit, &budget, &|| Ok(()));
            DISABLE_FACTORING.set(old);
            let guarded = result.unwrap().unwrap();
            assert!(guarded.rewritten.derive.is_empty());
            let sizes = (branches(&guarded.rewritten), budget.peak(), budget.used());
            drop(guarded);
            assert_eq!(budget.used(), 0);
            sizes
        };
        let flat = measure(true, 4096);
        let shared = measure(false, cap);
        eprintln!(
            "QL {case}, {} answers, (branches, peak bytes, retained bytes) flat {flat:?}, factored {shared:?}",
            expected.len()
        );
    }
}

#[test]
fn indexed_individuals_match_the_scan_and_observe_dataset_boundaries() {
    let mut data = String::from(
        "ex:A a owl:Class . owl:Thing rdfs:subClassOf ex:A .
        ex:a a owl:NamedIndividual . ex:b a ex:Ordinary . ex:c ex:p ex:d . ",
    );
    for i in 0..40 {
        for j in 0..40 {
            data.push_str(&format!("ex:s{i} ex:p ex:s{j} . "));
        }
    }
    let s = test_store(&data);
    let snap = s.snapshot();
    let t = tbox(&format!("{PREFIXES}{data}"));
    let text = "SELECT ?x { ?x a ex:A }";
    let query = parse(&format!("PREFIX ex: <{EX}> {text}"));
    let budget = crate::budget::Budget::new(None);
    let rewrite = |index| {
        let n = std::cell::Cell::new(0);
        let result = rewrite_scoped(
            &query,
            &[],
            &t,
            &[],
            1024,
            &budget,
            None,
            Some(&snap),
            index,
            &|| {
                n.set(n.get() + 1);
                Ok(())
            },
        )
        .unwrap()
        .unwrap();
        let sse = result.rewritten.query.to_sse();
        assert_eq!(sse.contains("strstarts"), !index);
        result.rewritten.query.to_string()
    };
    let opts = sparkles_core::sparql::QueryOptions::default();
    let reference = sorted_rows(&run_sparql(&s, &rewrite(false), &opts));
    assert_eq!(reference.len(), 44);
    assert_eq!(
        sorted_rows(&run_sparql(&s, &rewrite(true), &opts)),
        reference
    );
    assert_eq!(
        sorted_rows(&run_sparql(&s, text, &ql_opts(1024))),
        reference
    );
    let scoped = "SELECT ?x FROM <urn:empty> WHERE { ?x a ex:A }";
    assert!(sorted_rows(&run_sparql(&s, scoped, &ql_opts(1024))).is_empty());
    assert_eq!(budget.used(), 0);
}

#[test]
fn review_cold_ql_profile_check_warns_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing_subscriber::prelude::*;

    struct Warnings(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let meta = event.metadata();
            if meta.target() == "sparkles_reasoner::owl_ql" && *meta.level() == tracing::Level::WARN
            {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    let store = test_store("ex:p a owl:TransitiveProperty .");
    let _kept = KEPT_TEST_LOCK.lock();
    let req = SessionRead {
        snap: store.snapshot(),
        readable: None,
        stop: Arc::new(|| Ok(())),
        max_memory: None,
        memory_parent: None,
        no_cache: false,
    };
    let count = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(Warnings(count.clone()));
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..2 {
            let budget = crate::budget::Budget::new(None);
            let t = tbox_charged(&req, &crate::Inputs::default(), &budget).unwrap();
            assert_eq!(t.outside_count, 1);
        }
    });
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[test]
fn single_and_joined_data_alternatives_keep_their_own_bounds() {
    let store = test_store(
        r#"@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        ex:Small a owl:Class . ex:Marked a owl:Class .
        ex:p a owl:DatatypeProperty .
        [ a owl:Restriction ; owl:onProperty ex:p ; owl:someValuesFrom xsd:nonNegativeInteger ]
            rdfs:subClassOf ex:Small .
        ex:a a ex:Marked ; ex:p 0 .
        ex:b a ex:Marked ; ex:p 127.0 .
        ex:c a ex:Marked ; ex:p -1 .
        ex:d a ex:Marked ; ex:p -1.0 .
        ex:e a ex:Marked ; ex:p 1.5 .
        ex:f a ex:Marked ; ex:p "7"^^ex:unknown .
        ex:g a ex:Marked, ex:Small ; ex:p -999 ."#,
    );
    // The asserted type of g must survive even though its p value is out of range.
    let expected = ["a", "b", "g"].map(|name| format!("<{EX}{name}>"));
    for q in [
        "SELECT ?__ql1 { ?__ql1 a ex:Small }",
        "SELECT ?__ql1 { ?__ql1 a ex:Small, ex:Marked }",
    ] {
        let flat = run_flat_ql(&store, q, 1024, vec![]);
        let actual = run_sparql(&store, q, &ql_opts(1024));
        assert_eq!(actual.reasoning().unwrap().report.tables, 0);
        assert_eq!(sorted_rows(&flat), expected, "{q}");
        assert_eq!(sorted_rows(&actual), expected, "{q}");
    }
}
