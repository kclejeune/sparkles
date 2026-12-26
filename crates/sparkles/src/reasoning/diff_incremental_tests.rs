//! The incremental diff against its definition: two full closures and their difference.

use super::super::{INFERRED_GRAPH, ReasonRequest};
use super::analysis::overlay::take_observed;
use super::*;
use crate::store::{Store, StoreOptions};
use sparkles_reasoner::{Extras, GraphRef, Inputs, Method, Profile};
use std::sync::atomic::{AtomicBool, Ordering};

const PRE: &str = "PREFIX : <urn:t:> PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
    PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> PREFIX owl: <http://www.w3.org/2002/07/owl#>
    PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

/// How a comparison got its two states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    /// the first state's materialization, maintained in the overlay
    Incremental,
    /// the first state's stored closure beside a full closure of the second
    Reused,
    /// two full closures
    Reference,
}

fn update(dataset: &Dataset, text: &str) {
    dataset.update(&format!("{PRE}{text}")).unwrap();
}

fn candidate(dataset: &Dataset, text: &str) -> crate::preview::Preview {
    let options = crate::sparql::QueryOptions {
        write: crate::guard::WriteOptions {
            dry_run: Some(crate::preview::DryRun {
                retain_states: true,
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    crate::preview::catch(dataset.update_with(&format!("{PRE}{text}"), &options)).unwrap()
}

fn materialize(dataset: &Dataset, profile: &Profile) {
    materialize_inputs(dataset, profile, Inputs::default());
}

fn materialize_inputs(dataset: &Dataset, profile: &Profile, inputs: Inputs) {
    dataset
        .reasoning()
        .run(&ReasonRequest {
            profile: profile.clone(),
            inputs,
            ..Default::default()
        })
        .unwrap();
}

fn everything() -> DiffRequest {
    let mut request = DiffRequest::new("before", "after");
    request.all_changes = true;
    request.sample_limit = 100_000;
    request
}

fn reference(
    dataset: &Dataset,
    (from, to): (&Arc<Snapshot>, &Arc<Snapshot>),
    request: &DiffRequest,
) -> EntailmentDiff {
    let control = AnalysisControl::new(&request.analysis).unwrap();
    let program = analysis::program(dataset, &request.analysis).unwrap();
    let mut from_options = request.analysis.clone();
    from_options.access = request.from_access.clone().or(from_options.access);
    let mut to_options = request.analysis.clone();
    to_options.access = request.to_access.clone().or(to_options.access);
    let (a, b) = two_closures(
        dataset,
        (from, to),
        &program,
        (&from_options, &to_options),
        &control,
    )
    .unwrap();
    delta(a, b, (from.commit, to.commit), request, &control, None)
        .unwrap()
        .into_value()
}

/// Everything the dataset keeps that a comparison could disturb.
fn state_of(dataset: &Dataset) -> impl PartialEq + std::fmt::Debug {
    let snapshot = dataset.store().snapshot();
    (
        snapshot.commit,
        snapshot.len(),
        snapshot.generation.dvocab.len(),
        dataset.state().closure.kept(),
        dataset.state().closure.generation(),
        format!("{:?}", dataset.reasoning().record()),
    )
}

/// Compare as the public entry points do, check the result against the definition and
/// return it with the path taken.
fn checked(
    dataset: &Dataset,
    states: (&Arc<Snapshot>, &Arc<Snapshot>),
    request: &DiffRequest,
) -> (EntailmentDiff, Path) {
    let held = state_of(dataset);
    take_observed();
    REUSED.with(|count| count.set(0));
    let control = AnalysisControl::new(&request.analysis).unwrap();
    let diff = compare(dataset, states.0, states.1, request, &control)
        .unwrap()
        .into_value();
    let path = match (take_observed().as_slice(), REUSED.with(|count| count.get())) {
        ([(Method::Incremental, None)], 0) => Path::Incremental,
        ([], 1) => Path::Reused,
        ([], 0) => Path::Reference,
        other => panic!("an unexpected path: {other:?}"),
    };
    assert_eq!(state_of(dataset), held, "a comparison changes nothing");
    let expected = reference(dataset, states, request);
    assert_eq!(diff.to_json(), expected.to_json());
    (diff, path)
}

fn preview_checked(dataset: &Dataset, text: &str) -> (EntailmentDiff, Path) {
    let preview = candidate(dataset, text);
    let states = preview.states.as_ref().unwrap();
    checked(dataset, (&states.before, &states.after), &everything())
}

fn datasets() -> (tempfile::TempDir, Vec<Dataset>) {
    let dir = tempfile::tempdir().unwrap();
    let union = StoreOptions {
        union_default_graph: true,
        ..Default::default()
    };
    let all = vec![
        Dataset::memory(),
        Dataset::open(dir.path().join("db")).unwrap(),
        Dataset::from_store(Store::in_memory(union)),
    ];
    (dir, all)
}

fn rules(text: &str) -> Profile {
    Profile::Rules(text.into())
}

#[test]
fn multi_hop_additions_and_deletions_keep_facts_with_other_support() {
    let (_dir, all) = datasets();
    for dataset in &all {
        update(
            dataset,
            "INSERT DATA { :A rdfs:subClassOf :B . :B rdfs:subClassOf :C . :C rdfs:subClassOf :D .
                :X rdfs:subClassOf :C . :i a :A . :i a :X . :j a :A . GRAPH :g { :k a :A } }",
        );
        materialize(dataset, &Profile::RdfsSimple);

        let (diff, path) = preview_checked(dataset, "INSERT DATA { :new a :A }");
        assert_eq!(path, Path::Incremental);
        assert_eq!((diff.added, diff.removed), (3, 0));

        // :i keeps :C and :D through :X, and loses :B alone.
        let (diff, path) = preview_checked(dataset, "DELETE DATA { :i a :A }");
        assert_eq!(path, Path::Incremental);
        assert_eq!((diff.added, diff.removed), (0, 1));
        assert_eq!(diff.removed_triples[0][2].to_string(), "<urn:t:B>");

        // A schema edge in the middle of the chain, and another in its place.
        let (diff, path) = preview_checked(
            dataset,
            "DELETE DATA { :B rdfs:subClassOf :C } ; INSERT DATA { :B rdfs:subClassOf :E }",
        );
        assert_eq!(path, Path::Incremental);
        assert!(diff.added > 0 && diff.removed > 0);

        // Facts that move between asserted and derived are no consequence.
        for text in [
            "INSERT DATA { :i a :D }",
            "INSERT DATA { :A rdfs:subClassOf :D }",
        ] {
            let (diff, path) = preview_checked(dataset, text);
            assert_eq!(path, Path::Incremental);
            assert_eq!((diff.added, diff.removed), (0, 0), "{text}");
        }

        // No change, a change of other graphs, and one with no consequence.
        for text in [
            "INSERT DATA { :i a :A }",
            "INSERT DATA { GRAPH :g { :l a :A } }",
            "INSERT DATA { :unrelated :p 1 }",
        ] {
            let (diff, path) = preview_checked(dataset, text);
            assert_eq!(path, Path::Incremental, "{text}");
            assert_eq!((diff.added, diff.removed), (0, 0), "{text}");
        }

        let (diff, _) = preview_checked(dataset, "CLEAR DEFAULT");
        assert!(diff.removed > 0);
    }
}

#[test]
fn an_asserted_fact_that_was_derived_can_become_a_consequence_again() {
    let dataset = Dataset::memory();
    update(
        &dataset,
        "INSERT DATA { :A rdfs:subClassOf :B . :i a :A , :B }",
    );
    materialize(&dataset, &Profile::RdfsSimple);
    let (diff, path) = preview_checked(&dataset, "DELETE DATA { :i a :B }");
    assert_eq!((diff.added, diff.removed), (0, 0));
    assert_eq!(path, Path::Incremental);
    let (diff, _) = preview_checked(&dataset, "DELETE DATA { :i a :B . :i a :A }");
    assert_eq!((diff.added, diff.removed), (0, 0));
}

#[test]
fn findings_and_literal_typings_match_the_definition() {
    let (_dir, all) = datasets();
    for dataset in &all {
        update(
            dataset,
            "INSERT DATA { :Cat owl:disjointWith :Dog . :tom a :Cat . :Puppy rdfs:subClassOf :Dog .
                :age rdfs:range xsd:integer . :old :age \"ten\" }",
        );
        materialize(dataset, &Profile::OwlRl);
        let (diff, path) = preview_checked(
            dataset,
            "INSERT DATA { :tom a :Puppy . :tom :age \"three\" }",
        );
        assert_eq!(path, Path::Incremental);
        assert!(diff.findings_complete, "{:?}", diff.warnings);
        let mut found: Vec<_> = diff.new_findings.iter().map(|f| f.check).collect();
        found.sort_unstable();
        found.dedup();
        assert!(found.contains(&"disjoint-classes"), "{found:?}");
        assert!(found.len() > 1, "{found:?}");
        let (diff, _) = preview_checked(dataset, "DELETE DATA { :old :age \"ten\" }");
        assert!(diff.new_findings.is_empty());
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn quad(&mut self) -> String {
        let (a, b) = (self.below(5), self.below(5));
        let (i, j) = (self.below(6), self.below(6));
        match self.below(11) {
            0 | 1 => format!(":C{a} rdfs:subClassOf :C{b}"),
            2 => format!(":p{} rdfs:subPropertyOf :p{}", a % 3, b % 3),
            3 => format!(":p{} rdfs:domain :C{b}", a % 3),
            4 => format!(":p{} rdfs:range :C{b}", a % 3),
            5 => format!(":i{i} owl:sameAs :i{j}"),
            6 => format!(":p{} a owl:TransitiveProperty", a % 3),
            7 => format!(":i{i} :p{} {j}", a % 3),
            8 => format!(":i{i} :p{} :i{j}", a % 3),
            _ => format!(":i{i} a :C{a}"),
        }
    }

    fn change(&mut self) -> String {
        let mut quads =
            |n: u64| -> String { (0..n).map(|_| format!("{} . ", self.quad())).collect() };
        format!(
            "DELETE DATA {{ {} }} ; INSERT DATA {{ {} }}",
            quads(4),
            quads(3)
        )
    }
}

#[test]
fn random_changes_match_two_full_closures() {
    let profiles = [
        Profile::RdfsSimple,
        Profile::Rdfs,
        Profile::OwlRl,
        rules(
            "[t: (?a <urn:t:p0> ?b), (?b <urn:t:p0> ?c) -> (?a <urn:t:p0> ?c)]
             [s: (?a <urn:t:p1> ?b) -> (?b <urn:t:p1> ?a)]
             [u: (?a <urn:t:p1> ?b), (?a <urn:t:p0> ?c) -> (?c <urn:t:p2> ?b)]",
        ),
    ];
    for (n, profile) in profiles.iter().enumerate() {
        let (_dir, all) = datasets();
        for (d, dataset) in all.iter().enumerate() {
            let mut random = Random(0x9e37_79b9_7f4a_7c15 ^ ((n * 7 + d) as u64) << 20);
            let body: String = (0..24).map(|_| format!("{} . ", random.quad())).collect();
            update(dataset, &format!("INSERT DATA {{ {body} }}"));
            materialize(dataset, profile);
            for step in 0..10 {
                let text = random.change();
                let (_, path) = preview_checked(dataset, &text);
                assert_eq!(path, Path::Incremental, "{profile:?} {d} {step}: {text}");
                if step % 3 == 2 {
                    // The next steps start from a maintained materialization.
                    update(dataset, &text);
                    materialize(dataset, profile);
                }
            }
        }
    }
}

#[test]
fn several_input_graphs_support_one_fact_together() {
    let (_dir, all) = datasets();
    let inputs = Inputs {
        data_graphs: vec![GraphRef::Named("urn:t:a".into()), GraphRef::Default],
        ontology_graphs: vec![GraphRef::Named("urn:t:schema".into())],
        ..Default::default()
    };
    for dataset in &all {
        update(
            dataset,
            "INSERT DATA { :i a :A . GRAPH :a { :i a :A . :j a :A }
                GRAPH :schema { :A rdfs:subClassOf :B . :B rdfs:subClassOf :C }
                GRAPH :other { :A rdfs:subClassOf :Z } }",
        );
        materialize_inputs(dataset, &Profile::RdfsSimple, inputs.clone());
        // The other graph still asserts the premise.
        let (diff, path) = preview_checked(dataset, "DELETE DATA { GRAPH :a { :i a :A } }");
        assert_eq!((diff.added, diff.removed), (0, 0));
        assert_eq!(path, Path::Incremental);
        let (diff, path) = preview_checked(
            dataset,
            "DELETE DATA { :i a :A . GRAPH :a { :i a :A } } ;
             INSERT DATA { GRAPH :schema { :C rdfs:subClassOf :D } }",
        );
        assert_eq!(path, Path::Incremental);
        assert!(diff.added > 0 && diff.removed > 0);
        // An input graph that is gone changes what the program reads.
        let (diff, path) = preview_checked(dataset, "DROP GRAPH :schema");
        assert!(diff.removed > 0);
        assert_eq!(path, Path::Reused);
    }
}

#[test]
fn committed_states_and_branches_start_from_the_stored_closure() {
    let dir = tempfile::tempdir().unwrap();
    let dataset = Dataset::open(dir.path().join("db")).unwrap();
    update(
        &dataset,
        "INSERT DATA { :A rdfs:subClassOf :B . :B rdfs:subClassOf :C . :i a :A }",
    );
    materialize(&dataset, &Profile::RdfsSimple);
    let main = dataset.store().snapshot();
    dataset.create_branch("work", &Default::default()).unwrap();
    let work = dataset.branch("work").unwrap();
    update(
        &work,
        "DELETE DATA { :i a :A } ; INSERT DATA { :j a :A . :k a :B }",
    );
    let mut request = everything();
    (request.from, request.to) = ("main".into(), "work".into());
    take_observed();
    let diff = diff(&dataset, &request).unwrap();
    assert!(matches!(
        take_observed().as_slice(),
        [(Method::Incremental, None)]
    ));
    let to = work.store().snapshot();
    assert_eq!(
        diff.to_json(),
        reference(&dataset, (&main, &to), &request).to_json()
    );
    assert_eq!((diff.added, diff.removed), (3, 2));

    // Later commits of the same branch, before and after a rebuild of its index.
    update(&dataset, "INSERT DATA { :l a :B }");
    let head = dataset.store().snapshot();
    let (diff, path) = checked(&dataset, (&main, &head), &request);
    assert_eq!(
        ((diff.added, diff.removed), path),
        ((1, 0), Path::Incremental)
    );
    dataset.store().compact_with(&Default::default()).unwrap();
    update(&dataset, "INSERT DATA { :m a :B }");
    let head = dataset.store().snapshot();
    let (diff, path) = checked(&dataset, (&main, &head), &request);
    assert_eq!(
        ((diff.added, diff.removed), path),
        ((2, 0), Path::Incremental)
    );

    // Without the kept closure the facts saved with the dataset serve.
    dataset.state().closure.clear();
    let (_, path) = checked(&dataset, (&main, &head), &request);
    assert_eq!(path, Path::Incremental);
}

#[test]
fn a_materialization_that_does_not_describe_the_state_is_not_used() {
    let schema = "INSERT DATA { :A rdfs:subClassOf :B . :B rdfs:subClassOf :C . :i a :A }";
    let change = "INSERT DATA { :j a :A } ; DELETE DATA { :i a :A }";
    let fresh = || {
        let dataset = Dataset::memory();
        update(&dataset, schema);
        materialize(&dataset, &Profile::RdfsSimple);
        dataset
    };
    // Stale after a write to the input.
    let dataset = fresh();
    update(&dataset, "INSERT DATA { :k a :A }");
    assert_eq!(preview_checked(&dataset, change).1, Path::Reference);
    // Fresh after a write elsewhere.
    let dataset = fresh();
    update(&dataset, "INSERT DATA { GRAPH :g { :k a :A } }");
    assert_eq!(preview_checked(&dataset, change).1, Path::Incremental);
    // The record stays fresh when the inferred graph itself is edited.
    let dataset = fresh();
    update(
        &dataset,
        &format!("DELETE DATA {{ GRAPH <{INFERRED_GRAPH}> {{ :i a :C }} }}"),
    );
    assert_eq!(
        dataset.reasoning().status().unwrap().freshness.stale,
        Some(false)
    );
    assert_eq!(preview_checked(&dataset, change).1, Path::Reference);
    // Another program than the recorded one.
    let dataset = fresh();
    let preview = candidate(&dataset, change);
    let states = preview.states.as_ref().unwrap();
    let mut request = everything();
    request.analysis.program = Some(analysis::AnalysisProgram {
        profile: Profile::Rdfs,
        extras: Extras::default(),
        inputs: Inputs::default(),
    });
    let (_, path) = checked(&dataset, (&states.before, &states.after), &request);
    assert_eq!(path, Path::Reference);
    // An in-memory dataset without its kept closure has no generalized facts.
    let dataset = fresh();
    dataset.state().closure.clear();
    assert_eq!(preview_checked(&dataset, change).1, Path::Reference);
}

#[test]
fn programs_whose_runs_differ_are_derived_twice() {
    for text in [
        "[b: (?s <urn:t:p> ?o), makeTemp(?w) -> (?s <urn:t:q> ?w)]",
        "[k: (?s <urn:t:p> ?o), makeSkolem(?w, ?s) -> (?s <urn:t:q> ?w)]",
        "[c: (?s <urn:t:p> ?o) -> (_:c <urn:t:q> ?s)]",
        "[n: (?s <urn:t:p> ?o), now(?t) -> (?s <urn:t:q> ?t)]",
        "[v: (?s <urn:t:p> ?o), noValue(?s, <urn:t:r>) -> (?s <urn:t:q> ?o)]",
    ] {
        let dataset = Dataset::memory();
        update(&dataset, "INSERT DATA { :a :p 1 . :b :p 2 . :b :r 3 }");
        materialize(&dataset, &rules(text));
        let preview = candidate(&dataset, "INSERT DATA { :c :p 4 . :a :r 1 }");
        let states = preview.states.as_ref().unwrap();
        take_observed();
        REUSED.with(|count| count.set(0));
        let request = everything();
        let control = AnalysisControl::new(&request.analysis).unwrap();
        let diff = compare(&dataset, &states.before, &states.after, &request, &control).unwrap();
        assert!(take_observed().is_empty(), "{text}");
        assert_eq!(REUSED.with(|count| count.get()), 0, "{text}");
        // Only the change shows, never another blank node or time for the same premise.
        assert!(diff.added <= 1 && diff.removed <= 1, "{text}: {diff:?}");
    }
}

#[test]
fn a_restricted_second_state_is_derived_beside_the_stored_first() {
    use crate::access::{GraphAccess, GraphRule, Graphs};
    let dataset = Dataset::memory();
    let inputs = Inputs {
        data_graphs: ["urn:t:a", "urn:t:b"]
            .map(|g| GraphRef::Named(g.into()))
            .to_vec(),
        ..Default::default()
    };
    update(
        &dataset,
        "INSERT DATA { GRAPH :a { :A rdfs:subClassOf :B . :i a :A } GRAPH :b { :j a :A } }",
    );
    materialize_inputs(&dataset, &Profile::RdfsSimple, inputs);
    let head = dataset.store().snapshot();
    let grant = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["urn:t:a"], &[])),
        Graphs::none(),
    ));
    let mut request = everything();
    request.to_access = Some(grant.clone());
    let (diff, path) = checked(&dataset, (&head, &head), &request);
    assert_eq!(((diff.added, diff.removed), path), ((0, 1), Path::Reused));
    // A restricted first state never reads the whole materialization.
    (request.from_access, request.to_access) = (Some(grant), None);
    let (diff, path) = checked(&dataset, (&head, &head), &request);
    assert_eq!(
        ((diff.added, diff.removed), path),
        ((1, 0), Path::Reference)
    );
}

#[test]
fn limits_and_cancellation_stop_an_incremental_comparison() {
    let (_dir, all) = datasets();
    for dataset in &all {
        let body: String = (0..400).map(|i| format!(":i{i} a :A . ")).collect();
        update(
            dataset,
            &format!("INSERT DATA {{ :A rdfs:subClassOf :B . :B rdfs:subClassOf :C . {body} }}"),
        );
        materialize(dataset, &Profile::RdfsSimple);
        let held = state_of(dataset);
        let preview = candidate(dataset, "INSERT DATA { :new a :A . :C rdfs:subClassOf :D }");
        let states = preview.states.as_ref().unwrap();
        let run = |request: &DiffRequest| {
            let control = AnalysisControl::new(&request.analysis)?;
            compare(dataset, &states.before, &states.after, request, &control)
        };
        let code = |result: Result<AdmittedEntailmentDiff>| match result {
            Err(crate::Error::Component(error)) => error.code.to_string(),
            other => panic!("expected a component error, got {other:?}"),
        };
        for bytes in [1, 1 << 12, 1 << 16] {
            let mut request = everything();
            request.analysis.max_memory = Some(bytes);
            assert_eq!(code(run(&request)), "reasoning-budget", "{bytes}");
        }
        let mut request = everything();
        request.analysis.max_memory = Some(256 << 20);
        run(&request).unwrap();
        request.analysis.max_inferred = Some(100);
        assert_eq!(code(run(&request)), "reasoning-budget");
        let mut request = everything();
        request.sample_limit = 1;
        assert!(matches!(
            run(&request),
            Err(crate::Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Rows
        ));
        let flag = Arc::new(AtomicBool::new(false));
        let mut request = everything();
        request.analysis.cancel = Some(flag.clone());
        let control = AnalysisControl::new(&request.analysis).unwrap();
        flag.store(true, Ordering::Relaxed);
        assert!(matches!(
            compare(dataset, &states.before, &states.after, &request, &control),
            Err(crate::Error::Cancelled)
        ));
        assert_eq!(state_of(dataset), held);
        // The kept closure still serves the next materialization incrementally.
        update(dataset, "INSERT DATA { :later a :A }");
        materialize(dataset, &Profile::RdfsSimple);
        let run = dataset.reasoning().record().unwrap().run.unwrap();
        assert_eq!(run.method, "incremental");
    }
}

#[test]
fn a_comparison_returns_its_shared_memory_credit() {
    let pool = crate::sparql::pool::QueryPool::with_retained_capacity(64 << 20, 32 << 20).unwrap();
    let dataset = Dataset::from_store_with(
        Store::in_memory(Default::default()),
        crate::DatasetOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        },
    );
    let body: String = (0..400).map(|i| format!(":i{i} a :A . ")).collect();
    update(
        &dataset,
        &format!("INSERT DATA {{ :A rdfs:subClassOf :B . {body} }}"),
    );
    materialize(&dataset, &Profile::RdfsSimple);
    let baseline = pool.granted();
    let (diff, path) = preview_checked(&dataset, "INSERT DATA { :B rdfs:subClassOf :C }");
    assert_eq!(path, Path::Incremental);
    assert!(diff.added >= 401);
    assert_eq!(pool.granted(), baseline);
    // A refusal of the shared pool is reported as such and leaves nothing behind.
    let preview = candidate(&dataset, "INSERT DATA { :B rdfs:subClassOf :C }");
    let states = preview.states.as_ref().unwrap();
    let sibling = pool
        .work_parent()
        .reserve(pool.capacity() - pool.granted() - (32 << 10))
        .unwrap();
    let request = everything();
    let control = AnalysisControl::new(&request.analysis).unwrap();
    let refused = compare(&dataset, &states.before, &states.after, &request, &control);
    assert!(
        matches!(&refused, Err(crate::Error::BudgetExceeded(b))
            if b.kind == crate::BudgetKind::ServerMemory),
        "{refused:?}"
    );
    drop(sibling);
    assert_eq!(pool.granted(), baseline);
}

#[test]
fn a_materialization_that_read_other_graphs_than_a_new_run_is_not_reused() {
    use crate::access::{GraphAccess, GraphRule, Graphs};
    let (_dir, all) = datasets();
    let mut inputs = Inputs::default();
    inputs
        .location_mapping
        .names
        .insert("urn:t:x".into(), "urn:t:y".into());
    for dataset in &all {
        // The import names :x, which does not exist, so the run reads its location :y.
        update(
            dataset,
            "INSERT DATA { :o a owl:Ontology ; owl:imports :x . :i a :A .
                GRAPH :y { :A rdfs:subClassOf :B } }",
        );
        materialize_inputs(dataset, &Profile::RdfsSimple, inputs.clone());
        let (diff, path) = preview_checked(dataset, "INSERT DATA { :j a :A }");
        assert_eq!((path, diff.added), (Path::Incremental, 1));

        // A new run reads :x. The record watches :y alone and stays fresh.
        update(
            dataset,
            "INSERT DATA { GRAPH :x { :A rdfs:subClassOf :C . :C rdfs:subClassOf :D } }",
        );
        assert_eq!(
            dataset.reasoning().status().unwrap().freshness.stale,
            Some(false)
        );
        let (diff, path) = preview_checked(dataset, "INSERT DATA { :j a :A }");
        assert_eq!((path, diff.added), (Path::Reference, 2));

        // Beside a restricted second state, the first would otherwise be the
        // stored closure.
        let preview = candidate(dataset, "INSERT DATA { :j a :A }");
        let states = preview.states.as_ref().unwrap();
        let mut request = everything();
        request.to_access = Some(Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["urn:t:x"], &[])),
            Graphs::none(),
        )));
        let (_, path) = checked(dataset, (&states.before, &states.after), &request);
        assert_eq!(path, Path::Reference);
    }
}

#[test]
fn two_stored_closures_keep_the_inferences_of_their_runs_over_current_inputs() {
    let dataset = Dataset::memory();
    let mut inputs = Inputs::default();
    inputs
        .location_mapping
        .names
        .insert("urn:t:x".into(), "urn:t:y".into());
    update(
        &dataset,
        "INSERT DATA { :o a owl:Ontology ; owl:imports :x . :i a :A .
            GRAPH :y { :A rdfs:subClassOf :B } }",
    );
    materialize_inputs(&dataset, &Profile::RdfsSimple, inputs.clone());
    dataset.create_branch("work", &Default::default()).unwrap();
    let work = dataset.branch("work").unwrap();
    materialize_inputs(&work, &Profile::RdfsSimple, inputs);
    // The import of the second branch now names a graph that its run did not read.
    update(
        &work,
        "INSERT DATA { GRAPH :x { :A rdfs:subClassOf :C . :C rdfs:subClassOf :D } }",
    );
    for side in [&dataset, &work] {
        assert_eq!(
            side.reasoning().status().unwrap().freshness.stale,
            Some(false)
        );
    }
    let mut request = everything();
    (request.from, request.to) = ("main".into(), "work".into());
    take_observed();
    REUSED.with(|count| count.set(0));
    let stored = diff(&dataset, &request).unwrap();
    assert!(take_observed().is_empty());
    assert_eq!(REUSED.with(|count| count.get()), 0);
    // Both inferred graphs are read as they are, and the axioms of :x are assertions of
    // the second state, so neither side has a consequence that the other lacks.
    assert_eq!((stored.added, stored.removed), (0, 0));

    // A comparison that derives both states follows the import to :x.
    let states = (dataset.store().snapshot(), work.store().snapshot());
    let derived = reference(&dataset, (&states.0, &states.1), &request);
    assert!(derived.added > 0 && derived.removed > 0, "{derived:?}");
}
