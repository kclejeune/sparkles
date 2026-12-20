//! `reasoning=auto` (spec F17 §4, acceptance examples A4 and A5): a fresh
//! materialization is read, a stale one is never read silently, and a pattern whose
//! facts the materialization lacks is derived.

use sparkles::Dataset;
use sparkles::io::RdfFormat;
use sparkles::reasoning::reasoner::Profile;
use sparkles::reasoning::{Demand, QuerySetting, ReasonRequest, ReasoningMode};
use sparkles::sparql::{PlanInfo, QueryOptions};

const Q: &str = "PREFIX ex: <http://ex.org/> SELECT ?x { ?x a ex:B } ORDER BY ?x";

fn open() -> (tempfile::TempDir, Dataset) {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    ds.load_str(
        "@prefix ex: <http://ex.org/> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
         ex:C rdfs:subClassOf ex:B . ex:x a ex:C . ex:z a ex:B .",
        RdfFormat::Turtle,
    )
    .unwrap();
    (dir, ds)
}

fn materialize(ds: &Dataset, profile: Profile) {
    ds.reasoning()
        .run(&ReasonRequest {
            profile,
            ..Default::default()
        })
        .unwrap();
}

fn auto(ds: &Dataset, profile: Option<Profile>) -> QueryOptions {
    ds.inference_view(ReasoningMode::Auto(Demand {
        profile,
        max_derived: None,
    }))
    .unwrap()
    .query_options()
}

/// The answer, the `Sparkles-Reasoning` header and whether the query read the inferred
/// graph.
fn answers(ds: &Dataset, opts: &QueryOptions) -> (Vec<String>, Option<String>, bool) {
    let r = ds.query_with(Q, opts).unwrap();
    let rows: Vec<String> = r
        .rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values()[0].as_ref().unwrap().to_string())
        .collect();
    let applied = r.reasoning().cloned().expect("auto applies");
    (rows, applied.header(), applied.reads_inferred())
}

/// The `Reason` node of an EXPLAIN and its `Derive` children.
fn reason_node(ds: &Dataset, opts: &QueryOptions) -> PlanInfo {
    let (_, plan) = ds.explain(Q, opts).unwrap();
    assert_eq!(plan.operator, "Reason", "{plan:?}");
    plan
}

fn counter<'a>(node: &'a PlanInfo, name: &str) -> &'a serde_json::Value {
    node.counters
        .as_ref()
        .and_then(|c| c.get(name))
        .unwrap_or(&serde_json::Value::Null)
}

fn derive_nodes(plan: &PlanInfo) -> Vec<&PlanInfo> {
    plan.children
        .iter()
        .filter(|c| c.operator == "Derive")
        .collect()
}

/// A4 and A5: a fresh materialization is read without a `Sparkles-Reasoning` header,
/// and a stale one is not read, so the answer includes the new instance and the header
/// says what was derived. A re-run makes it fresh again.
#[test]
fn auto_reads_a_fresh_materialization_and_derives_over_a_stale_one() {
    let (_dir, ds) = open();
    materialize(&ds, Profile::Rdfs);
    let opts = auto(&ds, None);
    let (rows, header, read) = answers(&ds, &opts);
    assert_eq!(rows, ["<http://ex.org/x>", "<http://ex.org/z>"]);
    assert_eq!(
        header, None,
        "a fresh materialization answers without derivation"
    );
    assert!(read);
    let applied = ds
        .query_with(Q, &opts)
        .unwrap()
        .reasoning()
        .cloned()
        .unwrap();
    assert!(
        applied.nodes.is_empty() && applied.report.tables == 0,
        "rdfs holds no backward rule, so the query starts no session: {applied:?}"
    );
    let plan = reason_node(&ds, &opts);
    assert_eq!(counter(&plan, "materialization"), "fresh");
    let nodes = derive_nodes(&plan);
    assert_eq!(nodes.len(), 1);
    assert_eq!(counter(nodes[0], "source"), "materialized");
    assert!(counter(nodes[0], "readCost").is_number(), "{:?}", nodes[0]);
    assert!(
        counter(nodes[0], "deriveCost").is_number(),
        "{:?}",
        nodes[0]
    );
    assert!(
        counter(nodes[0], "readCost").as_f64() <= counter(nodes[0], "deriveCost").as_f64(),
        "{:?}",
        nodes[0]
    );

    // A4: the insert makes the materialization stale
    ds.update("PREFIX ex: <http://ex.org/> INSERT DATA { ex:y a ex:C }")
        .unwrap();
    let (rows, header, read) = answers(&ds, &opts);
    assert_eq!(
        rows,
        [
            "<http://ex.org/x>",
            "<http://ex.org/y>",
            "<http://ex.org/z>"
        ]
    );
    let header = header.expect("derived");
    assert!(header.starts_with("auto; derived="), "{header}");
    assert!(!read);
    let plan = reason_node(&ds, &opts);
    assert_eq!(counter(&plan, "materialization"), "not read");
    assert!(plan.description.contains("stale"), "{}", plan.description);
    let nodes = derive_nodes(&plan);
    assert_eq!(counter(nodes[0], "source"), "derived");
    assert!(
        counter(nodes[0], "reason")
            .as_str()
            .is_some_and(|r| r.contains("stale")),
        "{:?}",
        nodes[0]
    );

    // A5: after a re-run the inferred graph is read again
    materialize(&ds, Profile::Rdfs);
    let (rows, header, read) = answers(&ds, &opts);
    assert_eq!(
        rows,
        [
            "<http://ex.org/x>",
            "<http://ex.org/y>",
            "<http://ex.org/z>"
        ]
    );
    assert_eq!(header, None);
    assert!(read);
}

/// A materialization with another profile, or with rules the query's program lacks, is
/// not read: a top-level backward rule is skipped by the materializer, so a pattern in
/// its cone is derived while the others read.
#[test]
fn auto_derives_what_the_materialization_cannot_hold() {
    let (_dir, ds) = open();
    materialize(&ds, Profile::Rdfs);
    // another profile: never read (spec F17 §2.2)
    let owl = auto(&ds, Some(Profile::OwlRl));
    let (rows, header, read) = answers(&ds, &owl);
    assert_eq!(rows, ["<http://ex.org/x>", "<http://ex.org/z>"]);
    assert!(header.is_some(), "derived under another profile");
    assert!(!read);
    let plan = reason_node(&ds, &owl);
    assert!(plan.description.contains("profile"), "{}", plan.description);

    // forward and backward rules: the materialization holds the forward rule's facts
    let rules = "@prefix ex: <http://ex.org/>.
        [fwd: (?x rdf:type ex:C) -> (?x rdf:type ex:B)]
        [bwd: (?x ex:knows ?y) <- (?x rdf:type ex:B), (?y rdf:type ex:B)]";
    materialize(&ds, Profile::Rules(rules.to_string()));
    let opts = auto(&ds, None);
    let (rows, header, read) = answers(&ds, &opts);
    assert_eq!(rows, ["<http://ex.org/x>", "<http://ex.org/z>"]);
    assert_eq!(header, None);
    assert!(read);
    let both =
        "PREFIX ex: <http://ex.org/> SELECT ?x ?y { ?x a ex:B . ?x ex:knows ?y } ORDER BY ?x ?y";
    let r = ds.query_with(both, &opts).unwrap();
    assert_eq!(r.len(), 4, "every pair of B instances knows each other");
    let applied = r.reasoning().cloned().unwrap();
    assert_eq!(applied.read, 1, "the type pattern reads");
    assert_eq!(applied.report.tables, 1, "the knows pattern derives");
    let (_, plan) = ds.explain(both, &opts).unwrap();
    let knows = derive_nodes(&plan)
        .into_iter()
        .find(|n| n.description.contains("knows"))
        .expect("a Derive node for ex:knows");
    assert_eq!(counter(knows, "source"), "derived");
    assert!(
        counter(knows, "reason")
            .as_str()
            .is_some_and(|r| r.contains("backward")),
        "{knows:?}"
    );
}

/// The dataset setting (spec F17 §2.2) names the default mode, the profile and whether
/// a stale materialization may be read, and survives a reopen.
#[test]
fn the_query_setting_names_the_default_mode_and_the_stale_policy() {
    let (dir, ds) = open();
    assert_eq!(ds.default_reasoning_mode(), ReasoningMode::Materialized);
    assert!(ds.query_reasoning().is_none());
    let bad = ds
        .set_query_reasoning(Some(QuerySetting {
            default: Some("sometimes".into()),
            ..Default::default()
        }))
        .unwrap_err();
    assert!(bad.to_string().contains("default must be"), "{bad}");
    ds.set_query_reasoning(Some(QuerySetting {
        default: Some("auto".into()),
        profile: Some("rdfs".into()),
        stale: Some("allow".into()),
        ..Default::default()
    }))
    .unwrap();
    assert!(matches!(
        ds.default_reasoning_mode(),
        ReasoningMode::Auto(_)
    ));
    // the profile comes from the setting, so no materialization is needed to derive
    let mut opts = ds
        .inference_view(ds.default_reasoning_mode())
        .unwrap()
        .query_options();
    let (rows, header, _) = answers(&ds, &opts);
    assert_eq!(rows, ["<http://ex.org/x>", "<http://ex.org/z>"]);
    assert!(header.is_some(), "no materialization: derived");
    let plan = reason_node(&ds, &opts);
    assert!(
        plan.description.contains("no materialization"),
        "{}",
        plan.description
    );

    // a stale materialization is read when the setting allows it, and the plan says so.
    // The options are made again, since those above were made before the dataset had an
    // inferred graph to read.
    materialize(&ds, Profile::Rdfs);
    ds.update("PREFIX ex: <http://ex.org/> INSERT DATA { ex:y a ex:C }")
        .unwrap();
    opts = ds
        .inference_view(ds.default_reasoning_mode())
        .unwrap()
        .query_options();
    let (rows, header, read) = answers(&ds, &opts);
    assert_eq!(
        rows,
        ["<http://ex.org/x>", "<http://ex.org/z>"],
        "read stale"
    );
    assert_eq!(header, None);
    assert!(read);
    let plan = reason_node(&ds, &opts);
    assert_eq!(counter(&plan, "materialization"), "stale, read");
    let applied = ds
        .query_with(Q, &opts)
        .unwrap()
        .reasoning()
        .cloned()
        .unwrap();
    assert!(applied.reads_inferred());

    // the setting is kept in the dataset's directory; the options hold the dataset
    // through the auto reasoner, so they go first
    drop(applied);
    drop(opts);
    drop(ds);
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    let s = ds.query_reasoning().expect("kept");
    assert_eq!(s.default.as_deref(), Some("auto"));
    assert!(s.stale_allowed());
    ds.set_query_reasoning(None).unwrap();
    assert_eq!(ds.default_reasoning_mode(), ReasoningMode::Materialized);
    drop(ds);
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    assert!(ds.query_reasoning().is_none());
}

/// `budget.maxMillis` of the setting stops a derivation that runs longer, with the
/// reasoning budget's code, and `budget.maxDerived` applies when the query names none.
#[test]
fn the_setting_budget_bounds_a_derivation() {
    let (_dir, ds) = open();
    ds.set_query_reasoning(Some(QuerySetting {
        profile: Some("rdfs".into()),
        budget: sparkles::reasoning::setting::Budget {
            max_derived: Some(1),
            max_millis: None,
            max_union: None,
        },
        ..Default::default()
    }))
    .unwrap();
    // two instances of ex:B derive two facts, one more than the budget
    ds.update("PREFIX ex: <http://ex.org/> INSERT DATA { ex:y a ex:C }")
        .unwrap();
    let opts = ds
        .inference_view(ReasoningMode::Demand(Demand::default()))
        .unwrap()
        .query_options();
    let e = match ds.query_with(Q, &opts) {
        Err(e) => e,
        Ok(_) => panic!("the budget of one derived fact was not applied"),
    };
    assert_eq!(e.code(), "reasoning-budget", "{e}");
    ds.set_query_reasoning(Some(QuerySetting {
        profile: Some("rdfs".into()),
        budget: sparkles::reasoning::setting::Budget {
            max_derived: None,
            max_millis: Some(0),
            max_union: None,
        },
        ..Default::default()
    }))
    .unwrap_err();
}

/// A dataset of `data` materialized with the Jena rules `rules`, and its answers to
/// `query` under `auto` and under `demand`, sorted.
fn auto_and_demand(data: &str, rules: &str, query: &str) -> (Vec<String>, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    ds.load_str(data, RdfFormat::Turtle).unwrap();
    materialize(&ds, Profile::Rules(rules.to_string()));
    let rows = |opts: &QueryOptions| {
        let mut rows: Vec<String> = ds
            .query_with(query, opts)
            .unwrap()
            .rows()
            .unwrap()
            .into_iter()
            .map(|row| {
                row.values()
                    .iter()
                    .map(|t| t.as_ref().map_or("UNDEF".into(), |t| t.to_string()))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        rows.sort();
        rows
    };
    let demand = ds
        .inference_view(ReasoningMode::Demand(Demand::default()))
        .unwrap()
        .query_options();
    (rows(&auto(&ds, None)), rows(&demand))
}

/// A forward rule that walks a list which backward rules make reads a cone the
/// materialization lacks, although none of its atoms names the list (review round 1).
#[test]
fn auto_follows_the_lists_a_builtin_reads_into_backward_rules() {
    let rules = "@prefix ex: <http://ex.org/>.
        [first: (?l rdf:first ?v) <- (?l ex:head ?v)]
        [rest: (?l rdf:rest rdf:nil) <- (?l ex:head ?v)]
        [member: (?s ex:items ?l), listMember(?l, ?m) -> (?s ex:member ?m)]";
    let (auto, demand) = auto_and_demand(
        "@prefix ex: <http://ex.org/> . ex:s ex:items ex:l . ex:l ex:head ex:a .",
        rules,
        "PREFIX ex: <http://ex.org/> SELECT ?m { ex:s ex:member ?m }",
    );
    assert_eq!(demand, ["<http://ex.org/a>"]);
    assert_eq!(auto, demand);
}

/// A materialization that skips a backward rule can hold a conclusion that `noValue`
/// draws from the rule's absence, which the whole program does not, so `auto` does not
/// read it beside derived facts (review round 1).
#[test]
fn auto_does_not_mix_a_materialization_with_negation_over_backward_rules() {
    let rules = "@prefix ex: <http://ex.org/>.
        [blocked: (?x ex:q ?y) <- (?x ex:seed ?y)]
        [eligible: (?x ex:seed ?y), noValue(?x, ex:q, ?y) -> (?x ex:r ?y)]";
    let (auto, demand) = auto_and_demand(
        "@prefix ex: <http://ex.org/> . ex:a ex:seed ex:b .",
        rules,
        "PREFIX ex: <http://ex.org/> SELECT ?p { ex:a ?p ex:b }",
    );
    assert!(
        !demand.contains(&"<http://ex.org/r>".to_string()),
        "{demand:?}"
    );
    assert_eq!(auto, demand);
}

/// `makeTemp`, `makeSkolem` and a blank node in a head make a new node on every run, so
/// the materialization's node and a derivation's node would both answer (review rounds 1
/// and 2).
#[test]
fn auto_does_not_mix_fresh_witnesses() {
    for make in [
        "[f: (?x ex:seed ?v), makeTemp(?n) -> (?x ex:node ?n)]",
        "[f: (?x ex:seed ?v), makeSkolem(?n, ?x, ?v) -> (?x ex:node ?n)]",
        "[f: (?x ex:seed ?v) -> (?x ex:node _:w)]",
        // a relation fact of a rule program (item 839) with a blank node in its head
        ".decl r(x, n)
         [f: (?x ex:seed ?v) -> r(?x, _:w)]
         [out: r(?x, ?n) -> (?x ex:node ?n)]",
    ] {
        let rules = format!(
            "@prefix ex: <http://ex.org/>.
            {make}
            [b: (?x ex:answer ?n) <- (?x ex:node ?n)]"
        );
        let (auto, demand) = auto_and_demand(
            "@prefix ex: <http://ex.org/> . ex:a ex:seed ex:b .",
            &rules,
            "PREFIX ex: <http://ex.org/> SELECT ?n { ex:a ex:node ?n . ex:a ex:answer ?answer }",
        );
        assert_eq!(demand.len(), 1, "{make}: {demand:?}");
        assert_eq!(auto.len(), demand.len(), "{make}: {auto:?}");
    }
}

/// A list builtin reads the list links that backward rules can add, so the list the
/// materialization saw can differ from the one a derivation sees and both lengths would
/// answer (review round 2).
#[test]
fn auto_does_not_mix_lists_that_backward_rules_extend() {
    let rules = "@prefix ex: <http://ex.org/>.
        [early: (?l rdf:rest ex:t) <- (?l ex:seed ex:a)]
        [delay: (?l ex:seed ex:a) -> (?l ex:step ex:a)]
        [links: (?l ex:step ex:a) -> (?l rdf:first ex:a), (?l rdf:rest rdf:nil), (?l ex:ready ex:yes)]
        [length: (?l ex:ready ex:yes), listLength(?l, ?n) -> (?l ex:length ?n)]";
    let (auto, demand) = auto_and_demand(
        "@prefix ex: <http://ex.org/> . ex:l ex:seed ex:a .
         ex:t <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> ex:b ;
              <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil> .",
        rules,
        "PREFIX ex: <http://ex.org/> SELECT ?n { ex:l ex:length ?n }",
    );
    assert_eq!(auto, demand);
}

/// A query whose dataset leaves out the default graph reads a fresh materialization
/// under `auto`, and EXPLAIN describes it as the query runs (review round 1).
#[test]
fn explain_agrees_with_a_read_that_derives_nothing() {
    let (_dir, ds) = open();
    materialize(&ds, Profile::Rdfs);
    let opts = auto(&ds, None);
    let q = "SELECT ?s FROM <urn:g> { ?s ?p ?o }";
    ds.query_with(q, &opts).unwrap();
    let (_, plan) = ds.explain(q, &opts).unwrap();
    assert_eq!(plan.operator, "Reason", "{plan:?}");
}

/// Concurrent changes of the setting leave the setting in memory equal to the one a
/// reopen reads (review round 1).
#[test]
fn concurrent_setting_changes_keep_memory_and_file_equal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let ds = Dataset::open(&path).unwrap();
    std::thread::scope(|scope| {
        for t in 0..4 {
            let ds = ds.clone();
            scope.spawn(move || {
                for i in 0..50 {
                    let setting = if (i + t) % 3 == 0 {
                        None
                    } else {
                        Some(QuerySetting {
                            default: Some(if (i + t) % 2 == 0 { "auto" } else { "demand" }.into()),
                            budget: sparkles::reasoning::setting::Budget {
                                max_derived: Some(1 + i * 10 + t),
                                max_millis: None,
                                max_union: None,
                            },
                            ..Default::default()
                        })
                    };
                    ds.set_query_reasoning(setting).unwrap();
                }
            });
        }
    });
    let live = ds.query_reasoning();
    let mut on_disk = sparkles::reasoning::setting::read(&path);
    // the file carries its format version, which the setting in memory leaves unset
    if let Some(s) = on_disk.as_mut() {
        s.query_reasoning_format = 0;
    }
    assert_eq!(live, on_disk);
}

#[test]
fn auto_owl_ql_registered_property() {
    check_owl_ql_registered_property(None);
}

#[test]
fn auto_owl_ql_registered_property_with_max_millis() {
    check_owl_ql_registered_property(Some(60_000));
}

fn check_owl_ql_registered_property(max_millis: Option<u64>) {
    use oxrdf::{Literal, Term};
    use sparkles::reasoning::setting::Budget;
    use sparkles::sparql::extensions::{
        ArgumentShape, ExtensionRegistry, PropertyContext, PropertyDescriptor, PropertyFunction,
        PropertyInput, PropertyPosition, PropertyRow, PropertyStream, ScalarError,
    };

    struct TagPf;
    struct OneRow(Option<PropertyRow>);

    impl PropertyStream for OneRow {
        fn next(&mut self, _: &PropertyContext<'_>) -> Result<Option<PropertyRow>, ScalarError> {
            Ok(self.0.take())
        }
    }

    impl PropertyFunction for TagPf {
        fn open<'query>(
            &self,
            _: PropertyContext<'query>,
            input: PropertyInput,
        ) -> Result<Box<dyn PropertyStream + 'query>, ScalarError> {
            let row = input.subject[0].as_ref().map(|subject| PropertyRow {
                subject: vec![None],
                object: vec![Some(Term::Literal(Literal::new_simple_literal(format!(
                    "pf:{subject}"
                ))))],
            });
            Ok(Box::new(OneRow(row)))
        }
    }

    let mut registry = ExtensionRegistry::builder();
    registry
        .register_property(
            PropertyDescriptor::new(
                "http://ex.org/customPf",
                ArgumentShape::Term,
                ArgumentShape::Term,
                vec![PropertyPosition::Subject(0)],
                vec![PropertyPosition::Object(0)],
                TagPf,
            )
            .unwrap(),
        )
        .unwrap();
    let registry = registry.build();

    // A subproperty declaration must not turn a stored relation into a callback.
    // Only an explicit call receives the subject bound by the type pattern.
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    ds.load_str(
        r#"@prefix ex: <http://ex.org/> .
           @prefix owl: <http://www.w3.org/2002/07/owl#> .
           @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
           ex:A a owl:Class .
           ex:rel a owl:ObjectProperty .
           ex:customPf a owl:ObjectProperty ; rdfs:subPropertyOf ex:rel .
           ex:bob a ex:A ; ex:rel "stored-rel" ."#,
        RdfFormat::Turtle,
    )
    .unwrap();
    if let Some(ms) = max_millis {
        ds.set_query_reasoning(Some(QuerySetting {
            budget: Budget {
                max_millis: Some(ms),
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
    }
    let query = "PREFIX ex: <http://ex.org/> SELECT ?v { ?x a ex:A . ?x ex:rel ?v }";
    let values = |query: &str, opts: &QueryOptions| {
        let result = ds.query_with(query, opts).unwrap();
        assert_eq!(result.reasoning().unwrap().report.tables, 0);
        let mut rows: Vec<_> = result
            .rows()
            .unwrap()
            .into_iter()
            .map(|row| row.values()[0].as_ref().unwrap().to_string())
            .collect();
        rows.sort();
        rows
    };
    let mut auto_opts = auto(&ds, Some(Profile::OwlQl));
    assert_eq!(values(query, &auto_opts), ["\"stored-rel\""]);

    let mut demand_opts = ds
        .inference_view(ReasoningMode::Demand(Demand {
            profile: Some(Profile::OwlQl),
            ..Default::default()
        }))
        .unwrap()
        .query_options();
    demand_opts.extensions = Some(registry.clone());
    auto_opts.extensions = Some(registry);
    let explicit = "PREFIX ex: <http://ex.org/> SELECT ?v { ?x a ex:A . ?x ex:customPf ?v }";
    for opts in [&demand_opts, &auto_opts] {
        assert_eq!(values(query, opts), ["\"stored-rel\""]);
        assert_eq!(values(explicit, opts), ["\"pf:<http://ex.org/bob>\""]);
    }
}

/// `budget.maxMillis` bounds the OWL 2 QL rewriting, which a query answered by the
/// rewriting alone runs without starting a session.
#[test]
fn the_time_budget_bounds_the_owl_ql_rewriting() {
    use sparkles::reasoning::auto::Limited;
    use sparkles::reasoning::reasoner::query::QueryReasoner;
    use sparkles::reasoning::reasoner::{Extras, Inputs};
    let (_dir, ds) = open();
    let r = QueryReasoner::new(Profile::OwlQl, &Extras::default(), Inputs::default()).unwrap();
    let opts = QueryOptions {
        reasoning: Some(std::sync::Arc::new(Limited::new(r.provider(), 0))),
        ..Default::default()
    };
    let e = match ds.query_with("ASK { ?x a <http://ex.org/B> }", &opts) {
        Err(e) => e,
        Ok(_) => panic!("a budget of 0 ms did not stop the rewriting"),
    };
    assert_eq!(e.code(), "reasoning-budget", "{e}");
}

#[test]
fn materialized_probe_obeys_the_time_budget_without_a_session() {
    use sparkles::reasoning::auto::Limited;
    let (_dir, ds) = open();
    materialize(&ds, Profile::Rdfs);
    let mut opts = auto(&ds, Some(Profile::Rdfs));
    let inner = opts.reasoning.take().unwrap();
    assert!(!inner.rewrites());
    opts.reasoning = Some(std::sync::Arc::new(Limited::new(inner, 0)));
    let err = ds.query_with(Q, &opts).err().expect("probe exceeded 0 ms");
    assert_eq!(err.code(), "reasoning-budget", "{err}");
}

#[test]
fn materialized_probe_routes_under_the_query_parent() {
    use sparkles::reasoning::auto::AutoProfileProvider;
    use sparkles::sparql::pool::QueryPool;
    let (_dir, ds) = open();
    materialize(&ds, Profile::RdfsSimple);
    let mut opts = auto(&ds, None);
    // Force both rewrite and probe to route. Only the query parent can admit the work.
    opts.no_cache = true;
    opts.pool = Some(QueryPool::new(64 << 20));
    opts.reasoning = Some(std::sync::Arc::new(AutoProfileProvider::new(
        ds.clone(),
        Default::default(),
        Default::default(),
        true,
        false,
        None,
        None,
        Some(QueryPool::new(1)),
    )));
    let result = ds.query_with(Q, &opts).unwrap();
    let applied = result.reasoning().unwrap();
    assert!(
        applied.reads_inferred() && applied.nodes.is_empty(),
        "{applied:?}"
    );
}

mod named_freshness {
    use super::*;
    use sparkles::history::{At, Retention};
    use sparkles::reasoning::reasoner::{GraphRef, Inputs, ProfileRequest};
    use sparkles::store::{Store, StoreOptions};
    use std::path::Path;

    const ADD: &str = "INSERT DATA { GRAPH <urn:onto> { <http://ex.org/y> a <http://ex.org/C> } }";
    const REMOVE: &str =
        "DELETE DATA { GRAPH <urn:onto> { <http://ex.org/y> a <http://ex.org/C> } }";
    const OTHER: &str =
        "INSERT DATA { GRAPH <urn:other> { <http://ex.org/y> a <http://ex.org/C> } }";

    fn seed(ds: &Dataset) -> u64 {
        ds.update("INSERT DATA { <http://ex.org/x> a <http://ex.org/C> .
            GRAPH <urn:onto> { <http://ex.org/C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/B> } }").unwrap();
        let record = ds
            .reasoning()
            .run(&ReasonRequest {
                inputs: Inputs {
                    ontology_graphs: vec![GraphRef::Named("urn:onto".into())],
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap()
            .record;
        assert!(
            record
                .watched_graphs
                .unwrap()
                .iter()
                .any(|g| g == "urn:onto")
        );
        record.commit.unwrap()
    }

    fn at(ds: &Dataset, n: u64, seq: u64, stale: bool) {
        let f = ds.reasoning().freshness_at(seq).unwrap();
        assert_eq!(f.stale, Some(stale), "at {seq}: {f:?}");
        assert_eq!(f.commits_since, seq.checked_sub(n));
        if stale && seq > n {
            assert!(f.reason.unwrap().ends_with("since materialization"));
        }
    }

    #[test]
    fn reversal_is_stale_in_every_read_order_and_after_reopen() {
        for (warm, reopen, query_first) in [
            (false, false, false),
            (false, false, true),
            (true, false, false),
            (false, true, true),
            (true, true, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut ds = Dataset::open(dir.path()).unwrap();
            let n = seed(&ds);
            ds.update(ADD).unwrap();
            if warm {
                at(&ds, n, n + 1, true);
            }
            ds.update(REMOVE).unwrap();
            if reopen {
                let uid = ds.snapshot().generation.uid;
                drop(ds);
                ds = Dataset::open(dir.path()).unwrap();
                assert_ne!(ds.snapshot().generation.uid, uid);
            }
            assert_eq!(ds.snapshot().commit, n + 2);
            let check_status = || {
                let status = ds.reasoning().status().unwrap();
                assert_eq!(status.freshness.stale, Some(true));
                assert_eq!(status.freshness.commits_since, Some(2));
            };
            if !query_first {
                check_status();
            }
            let opts = auto(&ds, None);
            let (rows, header, read) = answers(&ds, &opts);
            assert_eq!(rows, ["<http://ex.org/x>"]);
            assert!(!read && header.is_some());
            let plan = reason_node(&ds, &opts);
            assert!(plan.description.contains("stale"));
            assert_eq!(counter(&plan, "materialization"), "not read");
            assert_eq!(counter(derive_nodes(&plan)[0], "source"), "derived");
            check_status();
            at(&ds, n, n + 1, true);
            at(&ds, n, n, false);
            at(&ds, n, n + 2, true);
            let request = ds.reasoning().record().unwrap().rerun().unwrap();
            let new = ds.reasoning().run(&request).unwrap().record.commit.unwrap();
            assert_eq!(new, ds.snapshot().commit);
            at(&ds, new, new, false);
            assert!(answers(&ds, &opts).2);
        }
    }

    #[test]
    fn earlier_targets_do_not_inherit_later_changes() {
        for change_log in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let ds = Dataset::open_with(
                dir.path(),
                StoreOptions {
                    change_log,
                    ..Default::default()
                },
            )
            .unwrap();
            let n = seed(&ds);
            ds.update(OTHER).unwrap();
            ds.update(ADD).unwrap();
            ds.update(REMOVE).unwrap();
            ds.update("INSERT DATA { GRAPH <urn:other> { <urn:s> a <urn:T> } }")
                .unwrap();
            assert_eq!(ds.snapshot().commit, n + 4);
            for (seq, stale) in [
                (n + 4, true),
                (n + 2, true),
                (n + 1, false),
                (n + 3, true),
                (n, false),
                (n - 1, true),
                (n + 4, true),
            ] {
                at(&ds, n, seq, stale);
            }
            if change_log {
                ds.store().compact().unwrap();
                at(&ds, n, n + 4, true);
            }
        }
    }

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let target = to.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy_dir(&e.path(), &target);
            } else {
                std::fs::copy(e.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn independent_openings_cannot_share_positive_or_negative_answers() {
        for (a_first, advance) in [(true, false), (false, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let (left, right) = (dir.path().join("a"), dir.path().join("b"));
            let n = seed(&Dataset::open(&left).unwrap());
            copy_dir(&left, &right);
            let a = Dataset::open(&left).unwrap();
            let b = Dataset::open(&right).unwrap();
            a.update(OTHER).unwrap();
            b.update(ADD).unwrap();
            assert_eq!(a.store().dataset_id(), b.store().dataset_id());
            assert_eq!(a.snapshot().commit, b.snapshot().commit);
            assert!(!a.store().shares_family_with(b.store()));
            assert_ne!(a.snapshot().generation.uid, b.snapshot().generation.uid);
            if a_first {
                at(&a, n, n + 1, false);
            }
            if advance {
                b.update(OTHER).unwrap();
            }
            let (rows, _, read) = answers(&b, &auto(&b, None));
            assert!(!read);
            assert_eq!(rows, ["<http://ex.org/x>", "<http://ex.org/y>"]);
            at(&b, n, b.snapshot().commit, true);
            at(&a, n, n + 1, false);
            assert!(answers(&a, &auto(&a, None)).2);

            // Bring both copies to the same sequence with the original watched
            // contents. Only b has a change to those contents in its history.
            b.update(REMOVE).unwrap();
            a.update("DELETE DATA { GRAPH <urn:other> { <http://ex.org/y> a <http://ex.org/C> } }")
                .unwrap();
            if advance {
                a.update(OTHER).unwrap();
            }
            let head = b.snapshot().commit;
            assert_eq!(a.snapshot().commit, head);
            for (ds, stale) in [(&b, true), (&a, false), (&b, true)] {
                at(ds, n, head, stale);
                let (rows, _, read) = answers(ds, &auto(ds, None));
                assert_eq!(rows, ["<http://ex.org/x>"]);
                assert_eq!(read, !stale);
            }
        }
    }

    #[test]
    fn a_missing_middle_commit_cannot_be_hidden_by_pins_or_a_warm_negative() {
        for warm in [false, true] {
            let ds = Dataset::from_store(Store::in_memory(StoreOptions {
                change_log: false,
                ..Default::default()
            }));
            ds.store()
                .set_retention(Retention {
                    keep_commits: Some(10),
                    ..Default::default()
                })
                .unwrap();
            let n = seed(&ds);
            ds.store()
                .create_snapshot("baseline", &At::Head, None)
                .unwrap();
            ds.update(OTHER).unwrap();
            ds.update("INSERT DATA { GRAPH <urn:other> { <urn:s> a <urn:T> } }")
                .unwrap();
            if warm {
                at(&ds, n, n + 2, false);
            }
            ds.store().set_retention(Retention::default()).unwrap();
            assert!(
                !ds.store()
                    .history()
                    .reconstructable
                    .iter()
                    .any(|&(lo, hi)| (lo..=hi).contains(&(n + 1)))
            );
            let f = ds.reasoning().status().unwrap().freshness;
            assert_eq!(f.stale, Some(true));
            assert_eq!(f.commits_since, Some(2));
            assert_eq!(
                f.reason.as_deref(),
                Some("the changes since the materialization can no longer be read")
            );
        }
    }

    #[test]
    fn exact_names_and_transaction_boundaries_control_staleness() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update("INSERT DATA { <urn:o> <http://www.w3.org/2002/07/owl#imports> <urn:missing*> }")
            .unwrap();
        materialize(&ds, Profile::Rdfs);
        let n = ds.snapshot().commit;
        let record = ds.reasoning().record().unwrap();
        assert!(
            record
                .watched_graphs
                .unwrap()
                .iter()
                .any(|g| g == "urn:missing*")
        );
        ds.update(
            "INSERT DATA { GRAPH <urn:missing*> { <urn:x> a <urn:A> } };
                   DELETE DATA { GRAPH <urn:missing*> { <urn:x> a <urn:A> } };
                   INSERT DATA { GRAPH <urn:missing2> { <urn:x> a <urn:A> } }",
        )
        .unwrap();
        assert_eq!(ds.snapshot().commit, n + 1);
        at(&ds, n, n + 1, false);
        ds.update("INSERT DATA { GRAPH <urn:missing*> { <urn:x> a <urn:A> } }")
            .unwrap();
        ds.update("DELETE DATA { GRAPH <urn:missing*> { <urn:x> a <urn:A> } }")
            .unwrap();
        at(&ds, n, n + 3, true);
    }

    #[test]
    fn a_log_reset_invalidates_an_unchanged_head() {
        let ds = Dataset::memory();
        let n = seed(&ds);
        ds.update(OTHER).unwrap();
        at(&ds, n, n + 1, false);
        for enabled in [false, true] {
            ds.store()
                .set_change_log_settings(sparkles::store::ChangeLogSettings {
                    enabled: Some(enabled),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(ds.snapshot().commit, n + 1);
            assert_eq!(ds.reasoning().status().unwrap().freshness.stale, Some(true));
        }
    }

    #[test]
    fn summarized_bulk_commits_are_checked_against_their_parents() {
        use sparkles::store::{HistoryQuery, UnrecordedReason};
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open_with(
            dir.path(),
            StoreOptions {
                bulk_threshold: 10,
                change_log_bulk_max_quads: 1,
                ..Default::default()
            },
        )
        .unwrap();
        ds.store()
            .set_retention(Retention {
                keep_commits: Some(10),
                ..Default::default()
            })
            .unwrap();
        ds.update("INSERT DATA { GRAPH <urn:onto> { <urn:s> a <urn:T> } }")
            .unwrap();
        let n = ds
            .reasoning()
            .run(&ReasonRequest {
                inputs: Inputs {
                    data_graphs: vec![GraphRef::Named("urn:onto".into())],
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap()
            .record
            .commit
            .unwrap();
        for (graph, stale) in [("urn:other", false), ("urn:onto", true)] {
            let body: String = (0..40)
                .map(|i| format!("<urn:x{i}> <urn:p> \"{i}\" <{graph}> .\n"))
                .collect();
            ds.load_str(&body, RdfFormat::NQuads).unwrap();
            let head = ds.store().head_commit();
            assert!(head.bulk);
            let page = ds
                .store()
                .history_changes(&HistoryQuery::default())
                .unwrap();
            assert!(
                page.unrecorded
                    .iter()
                    .any(|u| u.reason == UnrecordedReason::Bulk
                        && u.from <= head.seq
                        && head.seq <= u.to)
            );
            at(&ds, n, head.seq, stale);
        }
        // Neither end is live after reopening and advancing once more. Read
        // the later target first so it cannot lend its change to the earlier one.
        drop(ds);
        let ds = Dataset::open(dir.path()).unwrap();
        ds.update(OTHER).unwrap();
        assert_eq!(ds.snapshot().commit, n + 3);
        for (seq, stale) in [(n + 2, true), (n + 1, false), (n + 3, true)] {
            at(&ds, n, seq, stale);
        }
    }

    #[test]
    fn reversed_named_edit_cannot_trigger_the_fresh_rl_preference() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        ds.load_str(
            "@prefix owl: <http://www.w3.org/2002/07/owl#> .
                     @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
                     @prefix ex: <http://ex.org/> .
                     ex:C a owl:Class ; rdfs:subClassOf ex:B .
                     ex:x a ex:C .",
            RdfFormat::Turtle,
        )
        .unwrap();
        ds.update("INSERT DATA { GRAPH <urn:onto> { <http://ex.org/B> a <http://www.w3.org/2002/07/owl#Class> } }").unwrap();
        ds.set_query_reasoning(Some(QuerySetting {
            default: Some("auto".into()),
            profile: Some("auto".into()),
            stale: Some("allow".into()),
            ..Default::default()
        }))
        .unwrap();
        let req = ReasonRequest {
            profile_request: Some(ProfileRequest::Auto),
            inputs: Inputs {
                ontology_graphs: vec![GraphRef::Named("urn:onto".into())],
                ..Default::default()
            },
            ..Default::default()
        };
        ds.reasoning().run(&req).unwrap();
        let mut opts = auto(&ds, None);
        let check = |opts: &QueryOptions, expected: &str| {
            assert_eq!(
                ds.query_routing_status(opts).unwrap().unwrap()["resolvedProfile"],
                expected
            );
            let (rows, _, read) = answers(&ds, opts);
            assert_eq!(rows, ["<http://ex.org/x>"]);
            assert_eq!(read, expected == "owl-rl");
        };
        check(&opts, "owl-rl");
        ds.update(ADD).unwrap();
        ds.update(REMOVE).unwrap();
        check(&opts, "owl-ql");
        check(&opts, "owl-ql");
        opts.no_cache = true;
        check(&opts, "owl-ql");
        ds.reasoning().run(&req).unwrap();
        opts.no_cache = false;
        check(&opts, "owl-rl");
    }

    fn stage_capture(ds: &Dataset, path: &Path) {
        let cap = ds.store().replication_capture("i17-stage").unwrap();
        for file in &cap.files {
            let dst = path.join(&file.path);
            std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
            let mut bytes = vec![0; file.len as usize];
            let mut offset = 0;
            while offset < bytes.len() {
                let read = file.read_at(offset as u64, &mut bytes[offset..]).unwrap();
                assert_ne!(read, 0);
                offset += read;
            }
            std::fs::write(dst, bytes).unwrap();
        }
    }

    #[test]
    fn pinned_auto_and_replacement_read_their_own_rows() {
        use sparkles::replication::{PrimaryRef, Role};
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("local");
        let upstream = dir.path().join("upstream");
        let stage = dir.path().join("stage");
        let n = seed(&Dataset::open(&local).unwrap());
        copy_dir(&local, &upstream);
        let primary = Dataset::open(&upstream).unwrap();
        let replica = Dataset::open(&local).unwrap();
        primary.update(OTHER).unwrap();
        replica.update(ADD).unwrap();
        replica.store().flush_change_log().unwrap();
        replica
            .set_role(Role::Replica {
                primary: PrimaryRef {
                    url: "http://127.0.0.1:3030".into(),
                    dataset: "ds".into(),
                },
            })
            .unwrap();
        let pinned = replica.snapshot();
        let mut opts = auto(&replica, None);
        opts.no_cache = true;
        stage_capture(&primary, &stage);
        replica.store().adopt_generation(&stage).unwrap();
        let replacement = replica.snapshot();
        assert_eq!(pinned.commit, n + 1);
        assert_eq!(replacement.commit, pinned.commit);
        assert_ne!(replacement.generation.uid, pinned.generation.uid);
        let read = |snap| {
            let result = sparkles::sparql::query(snap, Q, &opts).unwrap();
            let rows: Vec<_> = result
                .rows()
                .unwrap()
                .into_iter()
                .map(|row| row.values()[0].as_ref().unwrap().to_string())
                .collect();
            (rows, result.reasoning().unwrap().reads_inferred())
        };
        let (rows, inferred) = read(replacement.clone());
        assert_eq!(rows, ["<http://ex.org/x>"]);
        assert!(inferred);
        let (rows, inferred) = read(pinned);
        assert_eq!(rows, ["<http://ex.org/x>", "<http://ex.org/y>"]);
        assert!(!inferred);
        assert!(read(replacement).1);
    }

    #[test]
    fn same_head_adoption_supersedes_both_log_answers_across_reopen() {
        use sparkles::replication::{PrimaryRef, Role};
        for warm in [false, true] {
            for upstream_changed in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let local = dir.path().join("local");
                let upstream = dir.path().join("upstream");
                let stage = dir.path().join("stage");
                let n = seed(&Dataset::open(&local).unwrap());
                copy_dir(&local, &upstream);
                let primary = Dataset::open(&upstream).unwrap();
                let mut replica = Dataset::open(&local).unwrap();
                primary
                    .update(if upstream_changed { ADD } else { OTHER })
                    .unwrap();
                replica
                    .update(if upstream_changed { OTHER } else { ADD })
                    .unwrap();
                assert_eq!(primary.dataset_id(), replica.dataset_id());
                assert_eq!(primary.snapshot().commit, n + 1);
                assert_eq!(replica.snapshot().commit, n + 1);
                replica.store().flush_change_log().unwrap();
                replica
                    .set_role(Role::Replica {
                        primary: PrimaryRef {
                            url: "http://127.0.0.1:3030".into(),
                            dataset: "ds".into(),
                        },
                    })
                    .unwrap();
                if warm {
                    at(&replica, n, n + 1, !upstream_changed);
                }
                stage_capture(&primary, &stage);
                replica.store().adopt_generation(&stage).unwrap();
                for reopen in [false, true] {
                    if reopen {
                        drop(replica);
                        replica = Dataset::open(&local).unwrap();
                    }
                    assert!(
                        replica
                            .store()
                            .replication_file()
                            .min_history_generation
                            .is_some()
                    );
                    assert_eq!(replica.snapshot().commit, n + 1);
                    let (rows, _, read) = answers(&replica, &auto(&replica, None));
                    if upstream_changed {
                        assert_eq!(rows, ["<http://ex.org/x>", "<http://ex.org/y>"]);
                    } else {
                        assert_eq!(rows, ["<http://ex.org/x>"]);
                    }
                    assert_eq!(read, !upstream_changed, "warm={warm} reopen={reopen}");
                    at(&replica, n, n, false);
                    at(&replica, n, n + 1, upstream_changed);
                }
                // A second replacement starts from a compacted base. Its WAL
                // cannot prove N, even though the original local log still can.
                let floor = replica
                    .store()
                    .replication_file()
                    .min_history_generation
                    .unwrap();
                primary.store().compact().unwrap();
                let next = dir.path().join("stage-again");
                stage_capture(&primary, &next);
                replica.store().adopt_generation(&next).unwrap();
                for reopen in [false, true] {
                    if reopen {
                        drop(replica);
                        replica = Dataset::open(&local).unwrap();
                    }
                    assert!(
                        replica
                            .store()
                            .replication_file()
                            .min_history_generation
                            .unwrap()
                            > floor
                    );
                    let f = replica.reasoning().freshness_at(n + 1).unwrap();
                    assert_eq!(f.stale, Some(true));
                    assert_eq!(
                        f.reason.as_deref(),
                        Some("the changes since the materialization can no longer be read")
                    );
                    assert!(!answers(&replica, &auto(&replica, None)).2);
                }
            }
        }
    }

    #[test]
    fn a_later_witness_does_not_certify_the_gap_before_it() {
        for earlier_first in [false, true] {
            let ds = Dataset::memory();
            let n = seed(&ds);
            let toggle = |enabled| {
                ds.store()
                    .set_change_log_settings(sparkles::store::ChangeLogSettings {
                        enabled: Some(enabled),
                        ..Default::default()
                    })
                    .unwrap();
            };
            toggle(false);
            ds.update(OTHER).unwrap();
            toggle(true);
            ds.update(ADD).unwrap();
            ds.store().flush_change_log().unwrap();
            let gap = || {
                let f = ds.reasoning().freshness_at(n + 1).unwrap();
                assert_eq!(f.stale, Some(true));
                assert_eq!(f.commits_since, Some(1));
                assert_eq!(
                    f.reason.as_deref(),
                    Some("the changes since the materialization can no longer be read")
                );
            };
            if earlier_first {
                gap();
            }
            at(&ds, n, n + 2, true);
            gap();
            at(&ds, n, n + 2, true);
        }
    }

    #[test]
    fn a_refused_record_is_never_decoded_by_the_gap_reader() {
        use sparkles::store::{ChangeLogReadEvent, set_changelog_read_observer};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let ds = Dataset::memory();
        let n = seed(&ds);
        // One transaction. A matching graph key forces a record read and the
        // unrelated literal alone exceeds the decoded-record allowance.
        use oxrdf::{Literal, NamedNode, Quad};
        use sparkles::store::{HistoryBound, HistoryQuery};
        let iri = |s: &str| NamedNode::new(s).unwrap();
        let mut tx = ds.store().write();
        for (graph, value) in [
            ("urn:onto", "small".to_owned()),
            ("urn:other", "x".repeat((16 << 20) + 1)),
        ] {
            let q = Quad::new(
                iri("urn:x"),
                iri("urn:p"),
                Literal::new_simple_literal(value),
                iri(graph),
            );
            let ids = tx.encode_quad(&q, &mut Default::default()).unwrap();
            assert!(tx.insert(ids).unwrap());
        }
        tx.commit().unwrap();
        ds.store().flush_change_log().unwrap();
        assert_eq!(ds.snapshot().commit, n + 1);
        let page = HistoryQuery {
            from: Some(HistoryBound::Commit(n + 1)),
            graphs: vec![iri("urn:onto").into()],
            limit: 1,
            ..Default::default()
        };
        assert!(matches!(
            ds.store().published_history_changes(&page, 16 << 20),
            Err(sparkles::Error::BudgetExceeded(_))
        ));
        let decodes = Arc::new(AtomicUsize::new(0));
        let seen = decodes.clone();
        set_changelog_read_observer(Some(Arc::new(move |event| {
            if event == ChangeLogReadEvent::RecordDecode {
                seen.fetch_add(1, Ordering::Relaxed);
            }
        })));
        let f = ds.reasoning().freshness_at(n + 1).unwrap();
        set_changelog_read_observer(None);
        assert_eq!(decodes.load(Ordering::Relaxed), 0);
        assert_eq!(f.stale, Some(true));
        assert_eq!(
            f.reason.as_deref(),
            Some("the changes since the materialization can no longer be read")
        );
    }

    fn start_auto(
        ds: &Dataset,
        stop: std::sync::Arc<dyn Fn() -> sparkles::Result<()> + Send + Sync>,
    ) -> sparkles::Result<()> {
        let provider = auto(ds, None).reasoning.unwrap();
        provider
            .start(sparkles::sparql::reasoning::SessionRequest {
                snap: ds.snapshot(),
                readable: None,
                stop,
                max_memory: None,
                memory_parent: None,
                no_cache: true,
            })
            .map(drop)
    }

    #[test]
    fn cancellation_reaches_auto_while_an_unrelated_writer_is_held() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open_with(
            dir.path(),
            StoreOptions {
                change_log: false,
                ..Default::default()
            },
        )
        .unwrap();
        seed(&ds);
        ds.update(OTHER).unwrap();
        let writer = ds.store().write();
        let (tx, rx) = mpsc::channel();
        let other = ds.clone();
        let thread = std::thread::spawn(move || {
            let polls = AtomicUsize::new(0);
            // The original code enters an uninterruptible writer wait after
            // the fourth successful poll. The next poll must run while held.
            let result = start_auto(
                &other,
                Arc::new(move || {
                    if polls.fetch_add(1, Ordering::Relaxed) >= 4 {
                        Err(sparkles::Error::Cancelled)
                    } else {
                        Ok(())
                    }
                }),
            );
            // A second, uncancelled retained-state comparison must also finish
            // before the writer is released. Its graph is unrelated.
            let clean = other
                .reasoning()
                .freshness_at(other.snapshot().commit)
                .unwrap()
                .stale;
            tx.send((result, clean)).unwrap();
        });
        let before_release = rx.recv_timeout(Duration::from_secs(3));
        drop(writer);
        thread.join().unwrap();
        assert!(
            matches!(
                before_release,
                Ok((Err(sparkles::Error::Cancelled), Some(false)))
            ),
            "{before_release:?}"
        );
    }

    #[test]
    fn materialized_probe_cancellation_precedes_graph_rejection() {
        use sparkles::store::{ChangeLogReadEvent, set_changelog_read_observer};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let ds = Dataset::memory();
        seed(&ds);
        ds.update(ADD).unwrap();
        ds.store().flush_change_log().unwrap();
        let mut opts = auto(&ds, None);
        let cancel = Arc::new(AtomicBool::new(false));
        opts.cancel = Some(cancel.clone());
        set_changelog_read_observer(Some(Arc::new(move |event| {
            if event == ChangeLogReadEvent::CandidateCheck {
                cancel.store(true, Ordering::Relaxed);
            }
        })));
        let result = ds.query_with("ASK FROM <urn:onto> { ?s ?p ?o }", &opts);
        set_changelog_read_observer(None);
        assert!(matches!(result, Err(sparkles::Error::Cancelled)));
    }

    #[test]
    fn auto_stops_inside_a_log_scan_before_decoding_the_record() {
        use sparkles::store::{ChangeLogReadEvent, set_changelog_read_observer};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let ds = Dataset::memory();
        seed(&ds);
        ds.update(ADD).unwrap();
        ds.store().flush_change_log().unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let decoded = Arc::new(AtomicBool::new(false));
        let (cancel, read) = (cancelled.clone(), decoded.clone());
        set_changelog_read_observer(Some(Arc::new(move |event| match event {
            ChangeLogReadEvent::CandidateCheck => cancel.store(true, Ordering::Relaxed),
            ChangeLogReadEvent::RecordDecode => read.store(true, Ordering::Relaxed),
            _ => {}
        })));
        let result = start_auto(
            &ds,
            Arc::new(move || {
                if cancelled.load(Ordering::Relaxed) {
                    Err(sparkles::Error::Timeout)
                } else {
                    Ok(())
                }
            }),
        );
        set_changelog_read_observer(None);
        assert!(matches!(result, Err(sparkles::Error::Timeout)));
        assert!(!decoded.load(Ordering::Relaxed));
    }
}

#[test]
fn owl_ql_checks_a_terminology_edit_even_when_undone_before_the_next_read() {
    let (_dir, ds) = open();
    ds.set_query_reasoning(Some(QuerySetting {
        profile: Some("owl-ql".into()),
        ..Default::default()
    }))
    .unwrap();
    let status = || ds.owl_ql_status(&QueryOptions::default()).unwrap().unwrap();
    let initial = status();
    let axiom = "<urn:p> a <http://www.w3.org/2002/07/owl#TransitiveProperty>";
    ds.update(&format!("INSERT DATA {{ {axiom} }}")).unwrap();
    ds.update(&format!("DELETE DATA {{ {axiom} }}")).unwrap();
    let latest = status();
    assert_eq!(initial["outsideCount"], latest["outsideCount"]);
    assert_eq!(latest["checkedAt"], ds.head_commit().seq);
    ds.update("INSERT DATA { <urn:a> <urn:p> <urn:b> }")
        .unwrap();
    assert_eq!(status()["checkedAt"], latest["checkedAt"]);
}

#[test]
fn review_auto_derives_supported_answers_after_an_unrelated_commit() {
    use sparkles::access::{GraphAccess, Graphs};
    let (_dir, ds) = open();
    materialize(&ds, Profile::Rdfs);
    ds.update("INSERT DATA { GRAPH <urn:unrelated> { <urn:s> a <urn:T> } }")
        .unwrap();
    let mut opts = auto(&ds, None);
    assert!(answers(&ds, &opts).2);
    opts.graphs = Some(std::sync::Arc::new(GraphAccess::graphs(
        Graphs::All.supported(),
        Graphs::none(),
    )));
    let (rows, _, read) = answers(&ds, &opts);
    assert_eq!(rows, ["<http://ex.org/x>", "<http://ex.org/z>"]);
    assert!(!read);
}
