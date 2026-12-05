//! Equivalence, regression, budget/deadline, and micro-benchmark tests for SHACL
//! set-oriented vectorized execution, batched `sh:sparql` / ASK components, and
//! bounded cross-focus `conforms` memoization.

use oxrdf::{NamedNode, Term};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_shacl::{
    Shapes, TooManyResults, ValidateOptions, ValidationReport, ValidationResult, validate,
    validate_controlled, validate_node,
};
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct NormalizedResult {
    focus_node: String,
    result_path: Option<String>,
    value: Option<String>,
    source_shape: String,
    source_constraint_component: String,
    source_constraint: Option<String>,
    severity: String,
    messages: Vec<String>,
    details: Vec<NormalizedResult>,
}

fn normalize_result(r: &ValidationResult) -> NormalizedResult {
    let mut messages: Vec<String> = r.messages.iter().map(|m| m.to_string()).collect();
    messages.sort();
    let mut details: Vec<NormalizedResult> = r.details.iter().map(normalize_result).collect();
    details.sort();
    NormalizedResult {
        focus_node: r.focus_node.to_string(),
        result_path: r.result_path.as_ref().map(|p| p.to_sparql()),
        value: r.value.as_ref().map(|v| v.to_string()),
        source_shape: r.source_shape.to_string(),
        source_constraint_component: r.source_constraint_component.as_str().to_string(),
        source_constraint: r.source_constraint.as_ref().map(|t| t.to_string()),
        severity: r.severity.as_str().to_string(),
        messages,
        details,
    }
}

fn normalize(report: &ValidationReport) -> (bool, Vec<NormalizedResult>) {
    let mut rows: Vec<NormalizedResult> = report.results.iter().map(normalize_result).collect();
    rows.sort();
    (report.conforms, rows)
}

fn per_focus_oracle(
    snap: &Arc<sparkles_core::store::Snapshot>,
    shapes: &Shapes,
    focus_iris: &[String],
    opts: &ValidateOptions,
) -> ValidationReport {
    let mut results = Vec::new();
    for iri in focus_iris {
        let term = Term::NamedNode(NamedNode::new_unchecked(iri));
        let r = validate_node(snap, shapes, &term, opts).unwrap();
        results.extend(r.results);
    }
    ValidationReport {
        conforms: results.is_empty(),
        results,
    }
}

#[test]
fn vectorized_core_sweep_matches_per_focus_across_constraints_and_paths() {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1,
        ..Default::default()
    });

    // Multi-level class hierarchy, 20 shared departments, 600 employees spanning base
    // index + delta inserts/deletes + extra/excluded graphs.
    let mut nq = String::new();
    writeln!(
        nq,
        "<http://ex.org/SubDept> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/Dept> ."
    )
    .unwrap();
    for d in 0..20 {
        let cls = if d % 2 == 0 { "Dept" } else { "SubDept" };
        writeln!(
            nq,
            "<http://ex.org/dept{d}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/{cls}> ."
        )
        .unwrap();
        if d % 3 != 0 {
            writeln!(
                nq,
                "<http://ex.org/dept{d}> <http://ex.org/title> \"Dept {d}\" ."
            )
            .unwrap();
        }
    }
    writeln!(
        nq,
        "<http://ex.org/badDept> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Other> ."
    )
    .unwrap();

    let mut focus_iris = Vec::with_capacity(600);
    for i in 0..600 {
        let emp = format!("http://ex.org/emp{i}");
        focus_iris.push(emp.clone());
        writeln!(
            nq,
            "<{emp}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Emp> ."
        )
        .unwrap();

        // ex:age: inline integers, out-of-range, wrong datatype, missing, duplicate in extra graph.
        if i % 15 == 0 {
            // missing -> sh:minCount failure
        } else if i % 15 == 1 {
            writeln!(
                nq,
                "<{emp}> <http://ex.org/age> \"not-an-int\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
            )
            .unwrap();
        } else if i % 15 == 2 {
            writeln!(
                nq,
                "<{emp}> <http://ex.org/age> \"-5\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
            )
            .unwrap();
        } else if i % 15 == 3 {
            writeln!(
                nq,
                "<{emp}> <http://ex.org/age> \"25\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
            )
            .unwrap();
            writeln!(
                nq,
                "<{emp}> <http://ex.org/age> \"30\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
            )
            .unwrap();
        } else {
            let age = 18 + (i % 60);
            writeln!(
                nq,
                "<{emp}> <http://ex.org/age> \"{age}\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
            )
            .unwrap();
            // Duplicate in extra graph should deduplicate in RDF merge (not violate maxCount 1).
            writeln!(
                nq,
                "<{emp}> <http://ex.org/age> \"{age}\"^^<http://www.w3.org/2001/XMLSchema#integer> <http://ex.org/extra> ."
            )
            .unwrap();
        }
        // Excluded graph noise that must be ignored.
        writeln!(
            nq,
            "<{emp}> <http://ex.org/age> \"999\"^^<http://www.w3.org/2001/XMLSchema#integer> <http://ex.org/excluded> ."
        )
        .unwrap();

        // ex:dept: valid dept, badDept (class mismatch), or literal (nodeKind mismatch).
        if i % 11 == 0 {
            writeln!(nq, "<{emp}> <http://ex.org/dept> <http://ex.org/badDept> .").unwrap();
        } else if i % 11 == 1 {
            writeln!(nq, "<{emp}> <http://ex.org/dept> \"literal-dept\" .").unwrap();
        } else {
            writeln!(
                nq,
                "<{emp}> <http://ex.org/dept> <http://ex.org/dept{}> .",
                i % 20
            )
            .unwrap();
        }

        // ex:code: tests sh:in (>16 items), sh:pattern, sh:minLength.
        let code = if i % 13 == 0 {
            "BAD".to_string()
        } else {
            format!("C{:02}", i % 20)
        };
        writeln!(nq, "<{emp}> <http://ex.org/code> \"{code}\" .").unwrap();

        // Inverse path (^ex:manages): some employees have 0, 1, or 2 managers.
        if i % 5 != 0 {
            writeln!(
                nq,
                "<http://ex.org/mgr{}> <http://ex.org/manages> <{emp}> .",
                i % 10
            )
            .unwrap();
        }
        if i % 17 == 0 {
            writeln!(
                nq,
                "<http://ex.org/mgr99> <http://ex.org/manages> <{emp}> ."
            )
            .unwrap();
        }

        // Qualified value shape targets (ex:badge).
        writeln!(
            nq,
            "<{emp}> <http://ex.org/badge> <http://ex.org/gold{}> .",
            i % 4
        )
        .unwrap();
        if i % 4 == 0 {
            writeln!(
                nq,
                "<{emp}> <http://ex.org/badge> <http://ex.org/silver{}> .",
                i % 4
            )
            .unwrap();
        }
    }
    for b in 0..4 {
        writeln!(
            nq,
            "<http://ex.org/gold{b}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Gold> ."
        )
        .unwrap();
        writeln!(
            nq,
            "<http://ex.org/silver{b}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Silver> ."
        )
        .unwrap();
    }

    store
        .load(&[Source::from_bytes(nq.into_bytes(), RdfFormat::NQuads, None)])
        .unwrap();
    store.compact().unwrap();

    // Add live delta inserts and deletes so the sweep exercises base + delta merge.
    let before = store.snapshot();
    let mut tx = store.write();
    let emp5 = before.lookup_iri("http://ex.org/emp5").unwrap();
    let age_p = before.lookup_iri("http://ex.org/age").unwrap();
    let emp7 = before.lookup_iri("http://ex.org/emp7").unwrap();
    let extra_age = sparkles_core::id::Id::from_i64(200).unwrap();
    tx.insert([sparkles_core::id::Id::DEFAULT_GRAPH, emp5, age_p, extra_age])
        .unwrap();
    for key in before
        .scan_keys(sparkles_core::index::Perm::Spo, &[emp7.0, age_p.0])
        .unwrap()
    {
        let q = sparkles_core::index::Perm::Spo.to_quad(&key);
        if q[0] == sparkles_core::id::Id::DEFAULT_GRAPH {
            tx.delete(q).unwrap();
        }
    }
    tx.commit().unwrap();
    let snap = store.snapshot();

    let in_list: String = (0..20)
        .map(|k| format!("\"C{k:02}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let shapes_ttl = format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

         ex:DeptShape a sh:NodeShape ;
             sh:property [ sh:path ex:title ; sh:minCount 1 ; sh:datatype xsd:string ] .

         ex:GoldShape a sh:NodeShape ; sh:class ex:Gold .
         ex:SilverShape a sh:NodeShape ; sh:class ex:Silver .

         ex:EmpShape a sh:NodeShape ;
             sh:targetClass ex:Emp ;
             sh:nodeKind sh:IRI ;
             sh:property [
                 sh:path ex:age ;
                 sh:minCount 1 ;
                 sh:maxCount 1 ;
                 sh:datatype xsd:integer ;
                 sh:minInclusive 0 ;
                 sh:maxInclusive 150 ;
             ] ;
             sh:property [
                 sh:path ex:dept ;
                 sh:nodeKind sh:IRI ;
                 sh:class ex:Dept ;
                 sh:node ex:DeptShape ;
             ] ;
             sh:property [
                 sh:path ex:code ;
                 sh:in ( {in_list} ) ;
                 sh:pattern \"^C[0-9]{{2}}$\" ;
                 sh:minLength 3 ;
             ] ;
             sh:property [
                 sh:path [ sh:inversePath ex:manages ] ;
                 sh:minCount 1 ;
                 sh:maxCount 1 ;
             ] ;
             sh:property [
                 sh:path ex:badge ;
                 sh:qualifiedValueShape ex:GoldShape ;
                 sh:qualifiedMinCount 1 ;
                 sh:qualifiedValueShapesDisjoint true ;
             ] ;
             sh:property [
                 sh:path ex:badge ;
                 sh:qualifiedValueShape ex:SilverShape ;
                 sh:qualifiedMinCount 1 ;
                 sh:qualifiedValueShapesDisjoint true ;
             ] ."
    );
    let shapes = Shapes::parse(&shapes_ttl, RdfFormat::Turtle, None).unwrap();

    let base_opts = ValidateOptions {
        data_graph: None,
        extra_graphs: vec!["http://ex.org/extra".into()],
        exclude_graphs: vec!["http://ex.org/excluded".into()],
        parallel: false,
        ..Default::default()
    };
    let par_opts = ValidateOptions {
        parallel: true,
        ..base_opts.clone()
    };
    // Tight budget disables class-instance pre-materialization & conforms memoization,
    // exercising the zero-alloc Subclasses scan fallback as well.
    let tight_opts = ValidateOptions {
        query_memory: Some(64 * 1024),
        ..base_opts.clone()
    };

    let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &base_opts);
    let vec_serial = validate(&snap, &shapes, &base_opts).unwrap();
    let vec_par = validate(&snap, &shapes, &par_opts).unwrap();
    let vec_tight = validate(&snap, &shapes, &tight_opts).unwrap();

    assert!(!oracle.conforms);
    assert_eq!(normalize(&vec_serial), normalize(&oracle));
    assert_eq!(normalize(&vec_par), normalize(&oracle));
    assert_eq!(normalize(&vec_tight), normalize(&oracle));
}

#[test]
fn vectorized_recursion_and_qualified_value_shape_match_per_focus() {
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    let mut node_iris = Vec::new();
    let mut holder_iris = Vec::new();
    for i in 0..320 {
        let u = format!("http://ex.org/n{i}");
        node_iris.push(u);
        writeln!(ttl, "ex:n{i} a ex:Node .").unwrap();
        match i % 4 {
            0 => writeln!(ttl, "ex:n{i} ex:next ex:n{} .", i + 1).unwrap(),
            1 => writeln!(ttl, "ex:n{i} ex:next ex:n{} .", i - 1).unwrap(), // 2-cycle
            2 => writeln!(ttl, "ex:n{i} ex:next ex:n{i} .").unwrap(),       // self-loop
            _ => {}                                                         // leaf
        }
        let h = format!("http://ex.org/h{i}");
        holder_iris.push(h);
        writeln!(
            ttl,
            "ex:h{i} a ex:Holder ; ex:ref ex:n{} , ex:n{} .",
            i % 16,
            (i + 2) % 16
        )
        .unwrap();
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    let shapes_ttl = "@prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix ex: <http://ex.org/> .

        ex:RecNot a sh:NodeShape ;
            sh:targetClass ex:Node ;
            sh:property [ sh:path ex:next ; sh:not ex:RecNot ] .

        ex:HolderShape a sh:NodeShape ;
            sh:targetClass ex:Holder ;
            sh:property [
                sh:path ex:ref ;
                sh:qualifiedValueShape ex:RecNot ;
                sh:qualifiedMinCount 1 ;
                sh:qualifiedMaxCount 1 ;
            ] .";
    let shapes = Shapes::parse(shapes_ttl, RdfFormat::Turtle, None).unwrap();

    let mut all_focus = node_iris;
    all_focus.extend(holder_iris);
    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let oracle = per_focus_oracle(&snap, &shapes, &all_focus, &opts);
    let vec_serial = validate(&snap, &shapes, &opts).unwrap();
    let vec_par = validate(
        &snap,
        &shapes,
        &ValidateOptions {
            parallel: true,
            ..opts
        },
    )
    .unwrap();
    assert_eq!(normalize(&vec_serial), normalize(&oracle));
    assert_eq!(normalize(&vec_par), normalize(&oracle));
}

#[test]
fn batched_sparql_and_ask_components_match_per_focus_across_constructs() {
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    let mut focus_iris = Vec::new();
    for i in 0..320 {
        focus_iris.push(format!("http://ex.org/x{i}"));
        writeln!(ttl, "ex:x{i} a ex:Thing ; ex:val {} .", i - 100).unwrap();
        if i % 2 == 0 {
            writeln!(ttl, "ex:x{i} ex:opt \"present\" .").unwrap();
        }
        if i % 3 == 0 {
            writeln!(ttl, "ex:x{i} ex:q 1 .").unwrap();
        }
        if i % 5 == 0 {
            writeln!(
                ttl,
                "ex:x{i} ex:tag \"ok_{i}\" , \"bad_{i}\" , \"ok2_{i}\" ."
            )
            .unwrap();
        } else if i % 5 != 1 {
            writeln!(ttl, "ex:x{i} ex:tag \"ok_{i}\" .").unwrap();
        }
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    let shapes_ttl = "@prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix ex: <http://ex.org/> .

        ex:SelectComp a sh:ConstraintComponent ;
            sh:parameter [ sh:path ex:maxVal ] ;
            sh:validator [
                sh:message \"val {$value} exceeds {$maxVal}\" ;
                sh:select '''
                    PREFIX ex: <http://ex.org/>
                    SELECT $this ?value WHERE {
                        $this ex:val ?value .
                        FILTER(?value > $maxVal)
                    }
                ''' ;
            ] .

        ex:AskValOnly a sh:ConstraintComponent ;
            sh:parameter [ sh:path ex:reqPrefix ] ;
            sh:validator [
                sh:message \"{$value} must start with {$reqPrefix}\" ;
                sh:ask 'ASK { FILTER(STRSTARTS(STR($value), $reqPrefix)) }' ;
            ] .

        ex:AskWithThis a sh:ConstraintComponent ;
            sh:parameter [ sh:path ex:floor ] ;
            sh:validator [
                sh:ask '''
                    PREFIX ex: <http://ex.org/>
                    ASK { $this ex:val ?v . FILTER(?v >= $floor) }
                ''' ;
            ] .

        ex:ThingShape a sh:NodeShape ;
            sh:targetClass ex:Thing ;
            ex:maxVal 150 ;
            ex:floor 0 ;
            sh:sparql [
                sh:select '''
                    PREFIX ex: <http://ex.org/>
                    SELECT $this WHERE {
                        OPTIONAL { $this ex:opt ?o }
                        FILTER(!BOUND(?o))
                    }
                ''' ;
            ] ;
            sh:sparql [
                sh:select '''
                    PREFIX ex: <http://ex.org/>
                    SELECT $this WHERE {
                        FILTER NOT EXISTS { $this ex:q ?q }
                    }
                ''' ;
            ] ;
            sh:sparql [
                sh:select '''
                    PREFIX ex: <http://ex.org/>
                    SELECT $this WHERE {
                        FILTER NOT EXISTS { ?s ex:q ?q . FILTER(?s = $this) }
                    }
                ''' ;
            ] ;
            sh:sparql [
                sh:select '''
                    PREFIX ex: <http://ex.org/>
                    SELECT $this WHERE {
                        $this ex:tag ?t
                    } GROUP BY $this HAVING (COUNT(?t) > 2)
                ''' ;
            ] ;
            sh:sparql [
                sh:select '''
                    PREFIX ex: <http://ex.org/>
                    SELECT (COUNT(?t) AS ?c) WHERE {
                        $this ex:tag ?t
                    } HAVING (COUNT(?t) = 0)
                ''' ;
            ] ;
            sh:sparql [
                sh:select '''
                    PREFIX ex: <http://ex.org/>
                    SELECT DISTINCT ?value WHERE {
                        { $this ex:val ?value . FILTER(?value < -90) }
                        UNION
                        { $this ex:val ?value . FILTER(?value > 210) }
                    }
                ''' ;
            ] ;
            sh:sparql [
                sh:select '''
                    PREFIX ex: <http://ex.org/>
                    SELECT $this ?value WHERE {
                        $this ex:tag ?value
                    } ORDER BY ?value LIMIT 1
                ''' ;
            ] ;
            sh:property [
                sh:path ex:tag ;
                ex:reqPrefix \"ok\" ;
            ] .";
    let shapes = Shapes::parse(shapes_ttl, RdfFormat::Turtle, None).unwrap();

    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &opts);
    let batched = validate(&snap, &shapes, &opts).unwrap();
    assert!(!oracle.conforms);
    assert_eq!(normalize(&batched), normalize(&oracle));
}

#[test]
fn vectorized_paths_enforce_max_results_budget_and_deadlines() {
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..400 {
        writeln!(ttl, "ex:e{i} a ex:E ; ex:age \"bad\" .").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    let core_shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
         ex:S a sh:NodeShape ; sh:targetClass ex:E ;
             sh:property [ sh:path ex:age ; sh:datatype xsd:integer ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let sparql_shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         ex:S a sh:NodeShape ; sh:targetClass ex:E ;
             sh:sparql [ sh:select 'PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE { $this ex:age ?value }' ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    for shapes in [&core_shapes, &sparql_shapes] {
        // 1. max_results cap
        let err = validate(
            &snap,
            shapes,
            &ValidateOptions {
                max_results: Some(5),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            err.downcast_ref::<TooManyResults>().is_some(),
            "expected TooManyResults, got {err:#}"
        );

        // 2. Expired deadline
        let err = validate(
            &snap,
            shapes,
            &ValidateOptions {
                deadline: Some(Instant::now() - Duration::from_secs(1)),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::Timeout)
            ),
            "expected Timeout, got {err:#}"
        );

        // 3. Cancellation flag
        let cancel = Arc::new(AtomicBool::new(true));
        let err = validate(
            &snap,
            shapes,
            &ValidateOptions {
                cancel: Some(cancel),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::Cancelled)
            ),
            "expected Cancelled, got {err:#}"
        );

        // 4. Controlled report-bytes cap
        let err = validate_controlled(
            &snap,
            shapes,
            &ValidateOptions {
                parallel: false,
                ..Default::default()
            },
            &QueryOptions::default(),
            Some(256),
        )
        .unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::BudgetExceeded(b))
                    if b.kind == sparkles_core::BudgetKind::Memory
            ),
            "expected BudgetExceeded(Memory), got {err:#}"
        );
    }
}

/// Reproducible micro-benchmark comparing set-oriented vectorized execution against
/// per-focus (`validate_node`) execution on both:
/// 1. `sh:sparql` + ASK `sh:ConstraintComponent` (batched query execution), and
/// 2. Core property sweep + `sh:class` + shared `sh:node` memoization.
#[test]
fn reproducible_micro_benchmark_vectorized_vs_per_focus() {
    let n_sparql = 1_500usize;
    let n_core = 4_000usize;
    let n_depts = 40usize;

    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::with_capacity(512 * 1024);
    ttl.push_str("@prefix ex: <http://ex.org/> .\n");
    for d in 0..n_depts {
        writeln!(ttl, "ex:d{d} a ex:Dept ; ex:label \"Dept {d}\" .").unwrap();
    }
    for i in 0..n_core {
        writeln!(
            ttl,
            "ex:p{i} a ex:Person ; ex:age {} ; ex:name \"Person {i}\" ; ex:dept ex:d{} ; ex:code \"OK_{i}\" .",
            20 + (i % 60),
            i % n_depts
        )
        .unwrap();
        if i < n_sparql {
            writeln!(ttl, "ex:p{i} a ex:SparqlTarget ; ex:score {} .", i % 100).unwrap();
        }
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();

    // Workload A: sh:sparql SELECT + ASK ConstraintComponent
    let sparql_shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         ex:CodePrefix a sh:ConstraintComponent ;
             sh:parameter [ sh:path ex:prefix ] ;
             sh:validator [ sh:ask 'ASK { FILTER(STRSTARTS(STR($value), $prefix)) }' ] .
         ex:S a sh:NodeShape ;
             sh:targetClass ex:SparqlTarget ;
             sh:sparql [
                 sh:select 'PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE { $this ex:score ?value . FILTER(?value < 5) }' ;
             ] ;
             sh:property [ sh:path ex:code ; ex:prefix \"OK_\" ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    // Workload B: Core PSO sweep + sh:class + shared sh:node memoization
    let core_shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
         ex:DeptShape a sh:NodeShape ;
             sh:property [ sh:path ex:label ; sh:minCount 1 ; sh:datatype xsd:string ] .
         ex:PersonShape a sh:NodeShape ;
             sh:targetClass ex:Person ;
             sh:property [ sh:path ex:age ; sh:minCount 1 ; sh:maxCount 1 ; sh:datatype xsd:integer ; sh:minInclusive 0 ; sh:maxInclusive 120 ] ;
             sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:datatype xsd:string ] ;
             sh:property [ sh:path ex:dept ; sh:minCount 1 ; sh:class ex:Dept ; sh:node ex:DeptShape ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let serial_opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };

    // Workload A timing
    let t0 = Instant::now();
    let r_sparql_batched = validate(&snap, &sparql_shapes, &serial_opts).unwrap();
    let sparql_batched_dur = t0.elapsed();

    let sparql_iris: Vec<String> = (0..n_sparql)
        .map(|i| format!("http://ex.org/p{i}"))
        .collect();
    let t1 = Instant::now();
    let r_sparql_per_focus = per_focus_oracle(&snap, &sparql_shapes, &sparql_iris, &serial_opts);
    let sparql_per_focus_dur = t1.elapsed();
    assert_eq!(normalize(&r_sparql_batched), normalize(&r_sparql_per_focus));

    // Workload B timing
    let t2 = Instant::now();
    let r_core_vec = validate(&snap, &core_shapes, &serial_opts).unwrap();
    let core_vec_dur = t2.elapsed();

    let core_iris: Vec<String> = (0..n_core).map(|i| format!("http://ex.org/p{i}")).collect();
    let t3 = Instant::now();
    let r_core_per_focus = per_focus_oracle(&snap, &core_shapes, &core_iris, &serial_opts);
    let core_per_focus_dur = t3.elapsed();
    assert_eq!(normalize(&r_core_vec), normalize(&r_core_per_focus));

    let sparql_speedup =
        sparql_per_focus_dur.as_secs_f64() / sparql_batched_dur.as_secs_f64().max(1e-9);
    let core_speedup = core_per_focus_dur.as_secs_f64() / core_vec_dur.as_secs_f64().max(1e-9);
    eprintln!(
        "SHACL-SPARQL+ASK ({n_sparql} focus): batched={:?}, per_focus={:?}, speedup={sparql_speedup:.1}x",
        sparql_batched_dur, sparql_per_focus_dur
    );
    eprintln!(
        "SHACL-Core sweep+class+memo ({n_core} focus): vectorized={:?}, per_focus={:?}, speedup={core_speedup:.1}x",
        core_vec_dur, core_per_focus_dur
    );
    assert!(
        sparql_speedup > 2.0,
        "expected batched SHACL-SPARQL speedup > 2x, got {sparql_speedup:.2}x"
    );
    assert!(
        core_speedup > 1.5,
        "expected vectorized core SHACL speedup > 1.5x, got {core_speedup:.2}x"
    );
}

#[test]
fn mutual_property_cycle_does_not_overflow_and_matches_scalar() {
    // Tests both below (< 256) and above (>= 256) the sweep threshold, with and without
    // sh:sparql constraints inside a mutual sh:property cycle.
    for count in [2usize, 260usize] {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        let mut focus_iris = Vec::with_capacity(count);
        for i in 0..count {
            focus_iris.push(format!("http://ex.org/n{i}"));
            writeln!(ttl, "ex:n{i} a ex:T ; ex:v {i} .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .
             @prefix ex: <http://ex.org/> .
             ex:A a sh:NodeShape ;
                 sh:targetClass ex:T ;
                 sh:nodeKind sh:Literal ;
                 sh:property ex:B .
             ex:B a sh:NodeShape ;
                 sh:property ex:A ;
                 sh:sparql [
                     sh:select 'PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE { $this ex:v ?value . FILTER(?value < 2) }' ;
                 ] .",
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let opts = ValidateOptions {
            parallel: false,
            ..Default::default()
        };
        let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &opts);
        let actual = validate(&snap, &shapes, &opts).unwrap();
        assert_eq!(normalize(&actual), normalize(&oracle), "count={count}");
    }
}

#[test]
fn arq_property_functions_preserve_initial_binding_in_select_and_ask() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .
              ex:x a ex:T ; ex:p \"alpha\" .
              ex:y a ex:T ; ex:p \"beta\" .
              ex:z a ex:T ; ex:p \"alpha\" ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let focus_iris = vec![
        "http://ex.org/x".to_string(),
        "http://ex.org/y".to_string(),
        "http://ex.org/z".to_string(),
    ];

    let shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         @prefix apf: <http://jena.apache.org/ARQ/property#> .

         ex:StrEqComp a sh:ConstraintComponent ;
             sh:parameter [ sh:path ex:mustEqual ] ;
             sh:validator [
                 sh:ask 'PREFIX apf: <http://jena.apache.org/ARQ/property#> ASK { ?s apf:str $value . FILTER(?s = $mustEqual) }' ;
             ] .

         ex:S a sh:NodeShape ;
             sh:targetClass ex:T ;
             sh:sparql [
                 sh:select 'PREFIX apf: <http://jena.apache.org/ARQ/property#> SELECT $this ?value WHERE { ?value apf:str $this }' ;
             ] ;
             sh:sparql [
                 sh:select 'PREFIX apf: <http://jena.apache.org/ARQ/property#> SELECT $this ?value WHERE { OPTIONAL { ?value apf:str $this } }' ;
             ] ;
             sh:property [
                 sh:path ex:p ;
                 ex:mustEqual \"alpha\" ;
             ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &opts);
    let actual = validate(&snap, &shapes, &opts).unwrap();
    assert!(!oracle.conforms);
    assert_eq!(normalize(&actual), normalize(&oracle));
}

#[test]
fn batched_select_and_ask_preserve_scalar_max_rows_budget() {
    // Exact Sol review reproduction: 40 distinct ex:p objects each on ex:x and ex:y
    // under max_rows = Some(64). Each per-focus invocation fits in 64 rows, whereas
    // combining both targets produces 80 rows.
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..40 {
        writeln!(ttl, "ex:x ex:p {i} .").unwrap();
        writeln!(ttl, "ex:y ex:p {i} .").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let focus_iris = vec!["http://ex.org/x".to_string(), "http://ex.org/y".to_string()];

    let select_shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         ex:S a sh:NodeShape ;
             sh:targetNode ex:x, ex:y ;
             sh:sparql [
                 sh:select 'PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE { $this ex:p ?value }' ;
             ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let ask_shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         ex:HasP a sh:ConstraintComponent ;
             sh:parameter [ sh:path ex:flag ] ;
             sh:validator [
                 sh:ask 'PREFIX ex: <http://ex.org/> ASK { $this ex:p ?o }' ;
             ] .
         ex:S a sh:NodeShape ;
             sh:targetNode ex:x, ex:y ;
             ex:flag true .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let v_opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let q_opts = QueryOptions {
        max_rows: Some(64),
        ..Default::default()
    };

    for shapes in [&select_shapes, &ask_shapes] {
        let oracle = per_focus_oracle(&snap, shapes, &focus_iris, &v_opts);
        let actual = validate_controlled(&snap, shapes, &v_opts, &q_opts, None)
            .expect("scalar-fitting max_rows must not fail in set-oriented validation");
        assert_eq!(normalize(&actual), normalize(&oracle));
    }
}

#[test]
fn volatile_bnode_and_afn_now_match_scalar_behavior() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .
              ex:x a ex:T .
              ex:y a ex:T ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let focus_iris = vec!["http://ex.org/x".to_string(), "http://ex.org/y".to_string()];

    let shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         ex:S a sh:NodeShape ;
             sh:targetNode ex:x, ex:y ;
             sh:sparql [
                 sh:message 'blank={$b}' ;
                 sh:select 'SELECT $this (BNODE() AS ?b) WHERE { }' ;
             ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &opts);
    let actual = validate(&snap, &shapes, &opts).unwrap();
    assert_eq!(normalize(&actual), normalize(&oracle));
}

#[test]
fn batched_select_with_sh_values_and_default_value_still_evaluates_expressions() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .
              ex:x a ex:T .
              ex:y a ex:T ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    for prop_clause in ["sh:values ex:computed ;", "sh:defaultValue ex:fallback ;"] {
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <http://www.w3.org/ns/shacl#> .
                 @prefix ex: <http://ex.org/> .
                 ex:S a sh:NodeShape ;
                     sh:targetNode ex:x, ex:y ;
                     sh:path ex:p ;
                     {prop_clause}
                     sh:sparql [ sh:select 'SELECT $this WHERE {{ }}' ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let opts = ValidateOptions {
            parallel: false,
            max_expr_nodes: 0,
            ..Default::default()
        };
        let err = validate(&snap, &shapes, &opts)
            .expect_err("sh:values/sh:defaultValue must still be evaluated under max_expr_nodes=0");
        assert!(
            matches!(
                err.downcast_ref::<sparkles_core::Error>(),
                Some(sparkles_core::Error::BudgetExceeded(b))
                    if b.kind == sparkles_core::BudgetKind::ValidationWork
            ),
            "expected ValidationWork BudgetExceeded for {prop_clause}, got {err:#}"
        );
    }
}

#[test]
fn synthetic_this_does_not_leak_into_sh_message_template() {
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .
              ex:x a ex:T .
              ex:y a ex:T ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();
    let focus_iris = vec!["http://ex.org/x".to_string(), "http://ex.org/y".to_string()];

    let shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         ex:S a sh:NodeShape ;
             sh:targetNode ex:x, ex:y ;
             sh:sparql [
                 sh:message 'at {$this} val {$val}' ;
                 sh:select 'SELECT (1 AS ?val) WHERE { }' ;
             ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &opts);
    let actual = validate(&snap, &shapes, &opts).unwrap();
    assert_eq!(normalize(&actual), normalize(&oracle));
    for r in &actual.results {
        assert_eq!(r.message(), Some("at {$this} val 1"));
    }
}

#[test]
fn wide_union_shares_batch_input_table_under_tight_memory() {
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    let mut focus_iris = Vec::new();
    for i in 0..64 {
        let iri = format!("http://ex.org/u{i}");
        focus_iris.push(iri);
        writeln!(ttl, "ex:u{i} a ex:T ; ex:p{} {i} .", i % 16).unwrap();
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    // 128-branch UNION query that previously cloned the batch input table per branch.
    let mut branches = Vec::with_capacity(128);
    for b in 0..128 {
        branches.push(format!("{{ $this ex:p{b} ?value }}"));
    }
    let query = format!(
        "PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE {{ {} }}",
        branches.join(" UNION ")
    );
    let shapes = Shapes::parse(
        &format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .
             @prefix ex: <http://ex.org/> .
             ex:S a sh:NodeShape ;
                 sh:targetClass ex:T ;
                 sh:sparql [ sh:select '''{query}''' ] ."
        ),
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let opts = ValidateOptions {
        parallel: false,
        query_memory: Some(256 * 1024),
        ..Default::default()
    };
    let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &opts);
    let actual = validate(&snap, &shapes, &opts).unwrap();
    assert_eq!(normalize(&actual), normalize(&oracle));
}

#[test]
fn max_results_preserves_scalar_error_precedence_over_sparql_failure() {
    // Exact Sol review reproduction: sh:class + sh:nodeKind fail on ex:x before sh:sparql
    // reports ?failure = true, so max_results = Some(1) must return TooManyResults.
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .
              ex:x a ex:T .
              ex:y a ex:T ."
                .to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    let shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         ex:S a sh:NodeShape ;
             sh:targetNode ex:x, ex:y ;
             sh:class ex:Missing ;
             sh:nodeKind sh:Literal ;
             sh:sparql [
                 sh:select 'SELECT $this (true AS ?failure) WHERE { }' ;
             ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let opts = ValidateOptions {
        parallel: false,
        max_results: Some(1),
        ..Default::default()
    };
    let scalar_err = validate_node(
        &snap,
        &shapes,
        &Term::NamedNode(NamedNode::new_unchecked("http://ex.org/x")),
        &opts,
    )
    .unwrap_err();
    assert!(
        scalar_err.downcast_ref::<TooManyResults>().is_some(),
        "scalar oracle should return TooManyResults, got {scalar_err:#}"
    );

    let err = validate(&snap, &shapes, &opts).unwrap_err();
    assert!(
        err.downcast_ref::<TooManyResults>().is_some(),
        "expected TooManyResults matching scalar precedence, got {err:#}"
    );
}

#[test]
fn deep_property_chain_discovery_is_iterative_and_polled_on_bounded_stack() {
    // Reproducer from Sol r2 P1: a pathless root with two targetNode focuses, a deep
    // chain of distinct pathless sh:property children (no SPARQL), and an sh:node whose
    // sh:defaultValue triggers BudgetKind::ValidationWork under max_expr_nodes = 0.
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();

    let depth = 8_000usize;
    let mut ttl = String::with_capacity(depth * 48 + 512);
    ttl.push_str(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         ex:B a sh:PropertyShape ;
             sh:path ex:absent ;
             sh:defaultValue ex:fallback .
         ex:S0 a sh:NodeShape ;
             sh:targetNode ex:x, ex:y ;
             sh:node ex:B ;
             sh:property ex:S1 .\n",
    );
    for i in 1..depth {
        writeln!(ttl, "ex:S{i} a sh:NodeShape ; sh:property ex:S{} .", i + 1).unwrap();
    }
    writeln!(ttl, "ex:S{depth} a sh:NodeShape .").unwrap();
    let shapes = Arc::new(Shapes::parse(&ttl, RdfFormat::Turtle, None).unwrap());

    // Run on a tightly bounded 512 KiB stack so an O(depth) recursive discovery walk
    // would overflow the stack.
    let snap_c = Arc::clone(&snap);
    let shapes_c = Arc::clone(&shapes);
    let handle = std::thread::Builder::new()
        .name("shacl-deep-discovery".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let err = validate(
                &snap_c,
                &shapes_c,
                &ValidateOptions {
                    parallel: false,
                    max_expr_nodes: 0,
                    ..Default::default()
                },
            )
            .expect_err("root sh:node ex:B defaultValue must fail with ValidationWork");
            assert!(
                matches!(
                    err.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::BudgetExceeded(b))
                        if b.kind == sparkles_core::BudgetKind::ValidationWork
                ),
                "expected ValidationWork BudgetExceeded, got {err:#}"
            );

            // Verify cancellation is polled during iterative discovery.
            let cancel = Arc::new(AtomicBool::new(true));
            let err = validate(
                &snap_c,
                &shapes_c,
                &ValidateOptions {
                    parallel: false,
                    cancel: Some(cancel),
                    ..Default::default()
                },
            )
            .expect_err("cancelled discovery must return Cancelled");
            assert!(
                matches!(
                    err.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::Cancelled)
                ),
                "expected Cancelled, got {err:#}"
            );
        })
        .unwrap();
    handle.join().unwrap();
}

struct ParentMetrics {
    live: Arc<std::sync::atomic::AtomicU64>,
    peak: Arc<std::sync::atomic::AtomicU64>,
    refusals: Arc<std::sync::atomic::AtomicU64>,
    live_at_first_reserve_after_last_refusal: Arc<std::sync::atomic::AtomicU64>,
    post_last_refusal_zero_starts: Arc<std::sync::atomic::AtomicU64>,
}

fn bounded_memory_parent(limit: u64) -> (sparkles_budget::ParentHandle, ParentMetrics) {
    use std::sync::atomic::{AtomicU64, Ordering};
    let live = Arc::new(AtomicU64::new(0));
    let peak = Arc::new(AtomicU64::new(0));
    let refusals = Arc::new(AtomicU64::new(0));
    let live_at_first_reserve_after_last_refusal = Arc::new(AtomicU64::new(u64::MAX));
    let post_last_refusal_zero_starts = Arc::new(AtomicU64::new(0));

    let live_r = Arc::clone(&live);
    let peak_r = Arc::clone(&peak);
    let refusals_r = Arc::clone(&refusals);
    let first_after_last_r = Arc::clone(&live_at_first_reserve_after_last_refusal);
    let zero_starts_r = Arc::clone(&post_last_refusal_zero_starts);
    let live_f = Arc::clone(&live);

    let domain = sparkles_budget::MemoryDomain::new();
    let handle = domain.parent(
        move |bytes| {
            let had_refusal = refusals_r.load(Ordering::Relaxed) > 0;
            let mut cur = live_r.load(Ordering::Relaxed);
            loop {
                let next = cur
                    .checked_add(bytes)
                    .ok_or(sparkles_budget::ParentRefused::Overflow)?;
                if next > limit {
                    refusals_r.fetch_add(1, Ordering::Relaxed);
                    // Reset post-refusal trackers so speculative chunk-refill fallbacks
                    // inside the same failing query don't mask the final fatal refusal.
                    first_after_last_r.store(u64::MAX, Ordering::Relaxed);
                    zero_starts_r.store(0, Ordering::Relaxed);
                    return Err(sparkles_budget::ParentRefused::Limit {
                        limit,
                        requested: bytes,
                        scope: sparkles_budget::Scope::Work,
                    });
                }
                match live_r.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
                {
                    Ok(_) => {
                        if had_refusal {
                            let _ = first_after_last_r.compare_exchange(
                                u64::MAX,
                                cur,
                                Ordering::Relaxed,
                                Ordering::Relaxed,
                            );
                            if cur == 0 && bytes > 0 {
                                zero_starts_r.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        peak_r.fetch_max(next, Ordering::Relaxed);
                        return Ok(());
                    }
                    Err(actual) => cur = actual,
                }
            }
        },
        move |bytes| {
            live_f.fetch_sub(bytes, Ordering::Relaxed);
        },
    );
    (
        handle,
        ParentMetrics {
            live,
            peak,
            refusals,
            live_at_first_reserve_after_last_refusal,
            post_last_refusal_zero_starts,
        },
    )
}

#[test]
fn scalar_memory_retries_release_batch_parent_reservations_for_ask_and_later_select_chunks() {
    use std::sync::atomic::Ordering;

    // 1. ASK retry under a tight query_memory_parent:
    //    Each passing target has 250 distinct ex:p matches, so scalar ASK (LIMIT 1) needs
    //    only a tiny parent reservation while batched DISTINCT ASK materializes all 25,000
    //    join rows and exceeds the tight parent allowance.
    {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        let mut focus_iris = Vec::new();
        for i in 0..100 {
            focus_iris.push(format!("http://ex.org/ok{i}"));
            writeln!(ttl, "ex:ok{i} a ex:T .").unwrap();
            for j in 0..250 {
                writeln!(ttl, "ex:ok{i} ex:p ex:o{j} .").unwrap();
            }
        }
        for i in 0..10 {
            focus_iris.push(format!("http://ex.org/bad{i}"));
            writeln!(ttl, "ex:bad{i} a ex:T .").unwrap();
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .
             @prefix ex: <http://ex.org/> .
             ex:HasP a sh:ConstraintComponent ;
                 sh:parameter [ sh:path ex:flag ] ;
                 sh:validator [
                     sh:ask 'PREFIX ex: <http://ex.org/> ASK { $this ex:p ?o }' ;
                 ] .
             ex:S a sh:NodeShape ;
                 sh:targetClass ex:T ;
                 ex:flag true .",
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let (scalar_parent, scalar_m) = bounded_memory_parent(u64::MAX);
        let scalar_opts = ValidateOptions {
            parallel: false,
            query_memory_parent: Some(scalar_parent),
            ..Default::default()
        };
        let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &scalar_opts);
        assert_eq!(scalar_m.live.load(Ordering::Relaxed), 0);
        let s_peak = scalar_m.peak.load(Ordering::Relaxed);

        let (batch_parent, batch_m) = bounded_memory_parent(u64::MAX);
        let _ = validate(
            &snap,
            &shapes,
            &ValidateOptions {
                parallel: false,
                query_memory_parent: Some(batch_parent),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(batch_m.live.load(Ordering::Relaxed), 0);
        let b_peak = batch_m.peak.load(Ordering::Relaxed);
        assert!(
            b_peak > s_peak.saturating_mul(2),
            "expected batched ASK peak ({b_peak}) > 2 * scalar peak ({s_peak})"
        );

        // Cap strictly below 2x scalar peak (and well below batched peak) so keeping the
        // failed batch context's parent reservation live during retry would refuse admission.
        let tight_limit = s_peak + (s_peak / 4).max(4096);
        assert!(tight_limit < b_peak);
        let (tight_parent, tight_m) = bounded_memory_parent(tight_limit);
        let actual = validate(
            &snap,
            &shapes,
            &ValidateOptions {
                parallel: false,
                query_memory_parent: Some(tight_parent),
                ..Default::default()
            },
        )
        .expect("ASK scalar retry must succeed after releasing failed batch reservations");
        assert_eq!(tight_m.live.load(Ordering::Relaxed), 0);
        assert!(tight_m.peak.load(Ordering::Relaxed) <= tight_limit);
        // The batch path hit parent refusal, released 100% of its parent reservations
        // (live == 0) before the first scalar preparation started, and all 110 focuses
        // then ran in scalar mode with zero subsequent refusals.
        assert!(tight_m.refusals.load(Ordering::Relaxed) >= 1);
        assert_eq!(
            tight_m
                .live_at_first_reserve_after_last_refusal
                .load(Ordering::Relaxed),
            0,
            "failed ASK batch must release all parent reservations before scalar retry starts"
        );
        assert_eq!(
            tight_m
                .post_last_refusal_zero_starts
                .load(Ordering::Relaxed),
            110,
            "expected all 110 focuses to execute as scalar retries after batch release"
        );
        assert_eq!(normalize(&actual), normalize(&oracle));
    }

    // 2. Later-chunk SELECT retry under a tight query_memory_parent:
    //    With query_memory = 512 KiB, chunk_size = 512. Chunk 0 (512 focuses, 1 row each)
    //    succeeds and emits findings; chunk 1 (32 focuses, 500 rows each = 16,000 rows)
    //    exceeds the tight parent allowance in batched mode, drops the batch context/plan,
    //    and retries chunk 1 in scalar mode while preserving all chunk-0 findings.
    {
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
        let mut focus_iris = Vec::new();
        for i in 0..512 {
            focus_iris.push(format!("http://ex.org/a{i:03}"));
            writeln!(ttl, "ex:a{i:03} a ex:T , ex:Chunk0 ; ex:p \"c0_{i}\" .").unwrap();
        }
        for i in 0..32 {
            focus_iris.push(format!("http://ex.org/z{i:03}"));
            writeln!(ttl, "ex:z{i:03} a ex:T .").unwrap();
            for j in 0..500 {
                writeln!(ttl, "ex:z{i:03} ex:p \"c1_{i}_{j}\" .").unwrap();
            }
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();

        let shapes = Shapes::parse(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .
             @prefix ex: <http://ex.org/> .
             ex:S a sh:NodeShape ;
                 sh:targetClass ex:T ;
                 sh:sparql [
                     sh:select 'PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE { $this ex:p ?value }' ;
                 ] .",
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let chunk0_only_shapes = Shapes::parse(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .
             @prefix ex: <http://ex.org/> .
             ex:S0 a sh:NodeShape ;
                 sh:targetClass ex:Chunk0 ;
                 sh:sparql [
                     sh:select 'PREFIX ex: <http://ex.org/> SELECT $this ?value WHERE { $this ex:p ?value }' ;
                 ] .",
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let query_mem = Some(512 * 1024);

        let (scalar_parent, scalar_m) = bounded_memory_parent(u64::MAX);
        let scalar_opts = ValidateOptions {
            parallel: false,
            query_memory: query_mem,
            query_memory_parent: Some(scalar_parent),
            ..Default::default()
        };
        let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &scalar_opts);
        assert_eq!(scalar_m.live.load(Ordering::Relaxed), 0);
        let s_peak = scalar_m.peak.load(Ordering::Relaxed);

        let (c0_parent, c0_m) = bounded_memory_parent(u64::MAX);
        let c0_rep = validate(
            &snap,
            &chunk0_only_shapes,
            &ValidateOptions {
                parallel: false,
                query_memory: query_mem,
                query_memory_parent: Some(c0_parent),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(c0_rep.results.len(), 512);
        let c0_peak = c0_m.peak.load(Ordering::Relaxed);

        let (batch_parent, batch_m) = bounded_memory_parent(u64::MAX);
        let _ = validate(
            &snap,
            &shapes,
            &ValidateOptions {
                parallel: false,
                query_memory: query_mem,
                query_memory_parent: Some(batch_parent),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(batch_m.live.load(Ordering::Relaxed), 0);
        let b_peak = batch_m.peak.load(Ordering::Relaxed);
        assert!(
            b_peak > s_peak.max(c0_peak) + 64 * 1024,
            "expected batched chunk-1 SELECT peak ({b_peak}) well above max(scalar={s_peak}, chunk0={c0_peak})"
        );

        let tight_limit = s_peak.max(c0_peak) + 8192;
        assert!(
            c0_peak <= tight_limit && tight_limit < b_peak,
            "c0_peak={c0_peak}, s_peak={s_peak}, tight_limit={tight_limit}, b_peak={b_peak}"
        );
        let (tight_parent, tight_m) = bounded_memory_parent(tight_limit);
        let actual = validate(
            &snap,
            &shapes,
            &ValidateOptions {
                parallel: false,
                query_memory: query_mem,
                query_memory_parent: Some(tight_parent),
                ..Default::default()
            },
        )
        .expect(
            "later-chunk SELECT retry must release batch reservations and preserve chunk-0 findings",
        );
        assert_eq!(tight_m.live.load(Ordering::Relaxed), 0);
        assert!(tight_m.peak.load(Ordering::Relaxed) <= tight_limit);
        // Chunk 1 hit parent refusal after chunk 0 succeeded, the batch context released
        // 100% of its parent reservations (live == 0) before the first scalar retry began,
        // and ONLY chunk 1's 32 focuses ran in scalar mode (not all 544) with zero further
        // refusals.
        assert!(tight_m.refusals.load(Ordering::Relaxed) >= 1);
        assert_eq!(
            tight_m
                .live_at_first_reserve_after_last_refusal
                .load(Ordering::Relaxed),
            0,
            "failed chunk-1 SELECT batch must release all parent reservations before scalar retry starts"
        );
        assert_eq!(
            tight_m
                .post_last_refusal_zero_starts
                .load(Ordering::Relaxed),
            32,
            "expected chunk 0 to complete in batched mode and only the 32 chunk-1 focuses to retry in scalar mode"
        );
        assert_eq!(actual.results.len(), 512 + 32 * 500);
        // The first 512 emitted results must be chunk 0's preserved batched findings.
        assert!(
            actual.results[..512]
                .iter()
                .all(|r| r.focus_node.to_string().contains("/a")),
            "first 512 findings must come from chunk 0 emitted before chunk-1 refusal"
        );
        assert_eq!(normalize(&actual), normalize(&oracle));
    }
}

#[test]
fn complex_property_paths_sweep_and_cache_match_per_focus_oracle() {
    let store = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://ex.org/> .\n\
         @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         ex:LeafA rdfs:subClassOf ex:MidA .\n\
         ex:LeafB rdfs:subClassOf ex:MidA .\n\
         ex:LeafC rdfs:subClassOf ex:MidB .\n\
         ex:MidA rdfs:subClassOf ex:Root .\n\
         ex:MidB rdfs:subClassOf ex:Root .\n\
         ex:Cyc1 ex:next ex:Cyc2 .\n\
         ex:Cyc2 ex:next ex:Cyc1 .\n\
         ex:SelfLoop ex:next ex:SelfLoop .\n\
         ex:Chain0 ex:next ex:Chain1 .\n\
         ex:Chain1 ex:next ex:Chain2 .\n",
    );
    let mut focus_iris = Vec::new();
    // > 1,024 focuses so `sweep_complex_property` enters its `parallel && >= 512` branch
    // across multiple `par_chunks(1024)` partitions.
    for i in 0..1_200 {
        let iri = format!("http://ex.org/item{i}");
        focus_iris.push(iri);
        let cls = match i % 4 {
            0 => "LeafA",
            1 => "LeafB",
            2 => "LeafC",
            _ => "Unrooted",
        };
        writeln!(ttl, "ex:item{i} a ex:Target , ex:{cls} .").unwrap();
        // Inverse sequence target: ex:parent <- ex:sub <- ex:item{i}
        let parent_id = i % 12;
        let mid_id = i % 24;
        writeln!(ttl, "ex:par{parent_id} ex:sub ex:mid{mid_id} .").unwrap();
        writeln!(ttl, "ex:mid{mid_id} ex:child ex:item{i} .").unwrap();
        if parent_id % 3 == 0 {
            writeln!(ttl, "ex:par{parent_id} a ex:ValidParent .").unwrap();
        }
        // Cycles vs acyclic chains vs isolated nodes for OneOrMore/ZeroOrMore.
        match i % 5 {
            0 => writeln!(ttl, "ex:item{i} ex:next ex:Cyc1 .").unwrap(),
            1 => writeln!(ttl, "ex:item{i} ex:next ex:SelfLoop .").unwrap(),
            2 => writeln!(ttl, "ex:item{i} ex:next ex:Chain0 .").unwrap(),
            3 => writeln!(ttl, "ex:item{i} ex:next ex:item{i} .").unwrap(),
            _ => {}
        }
        // Alternative path values
        if i % 2 == 0 {
            writeln!(ttl, "ex:item{i} ex:altA \"ok_{i}\" .").unwrap();
        } else {
            writeln!(ttl, "ex:item{i} ex:altB \"bad_{i}\" .").unwrap();
        }
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let snap = store.snapshot();

    let shapes = Shapes::parse(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix ex: <http://ex.org/> .
         @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
         ex:PrefixComp a sh:ConstraintComponent ;
             sh:parameter [ sh:path ex:prefix ] ;
             sh:validator [
                 sh:ask 'ASK { FILTER(STRSTARTS(STR($value), $prefix)) }' ;
             ] .
         ex:ComplexShape a sh:NodeShape ;
             sh:targetClass ex:Target ;
             sh:property [
                 sh:path ( rdf:type [ sh:zeroOrMorePath rdfs:subClassOf ] ) ;
                 sh:hasValue ex:Root ;
                 sh:minCount 2 ;
             ] ;
             sh:property [
                 sh:path [ sh:inversePath ( ex:sub ex:child ) ] ;
                 sh:class ex:ValidParent ;
                 sh:minCount 1 ;
             ] ;
             sh:property [
                 sh:path [ sh:oneOrMorePath ex:next ] ;
                 sh:minCount 1 ;
                 sh:maxCount 2 ;
             ] ;
             sh:property [
                 sh:path [ sh:alternativePath ( ex:altA ex:altB ) ] ;
                 ex:prefix \"ok_\" ;
             ] .",
        RdfFormat::Turtle,
        None,
    )
    .unwrap();

    let base_opts = ValidateOptions {
        parallel: false,
        ..Default::default()
    };
    let par_opts = ValidateOptions {
        parallel: true,
        ..Default::default()
    };
    let tight_opts = ValidateOptions {
        parallel: false,
        query_memory: Some(64 * 1024),
        ..Default::default()
    };

    // Oracle runs per-focus with cache explicitly disabled (`tight_opts`).
    let oracle = per_focus_oracle(&snap, &shapes, &focus_iris, &tight_opts);
    let serial = validate(&snap, &shapes, &base_opts).unwrap();
    let par = validate(&snap, &shapes, &par_opts).unwrap();
    let tight = validate(&snap, &shapes, &tight_opts).unwrap();

    assert!(!oracle.conforms);
    assert_eq!(normalize(&serial), normalize(&oracle));
    assert_eq!(normalize(&par), normalize(&oracle));
    assert_eq!(normalize(&tight), normalize(&oracle));
}
