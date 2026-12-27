//! A read of the input graphs that fails is an error, and never an absent fact, an empty
//! list or a hidden support. Each test damages the blocks of one index of a dataset on
//! disk, so that the scans over the other indexes still answer.

use crate::budget::{Budget, WorkingWarnings};
use crate::closure::DeletionOps;
use crate::engine;
use crate::explain::{ExplainInput, ExplainOptions, explain};
use crate::facts::{Base, Memo};
use crate::graph::{Graph, Triple};
use crate::incremental::tests::{compiled, limits};
use crate::incremental::{Closure, Plans, revive_overdeleted};
use crate::inputs::{Inputs, Resolved, resolve_ids_controlled, resolve_run, try_resolve};
use crate::maintain::recorded_derivation;
use crate::terms::Terms;
use crate::witness::Witnesses;
use crate::{
    Extras, GraphRef, Incremental, Profile, ProfileRequest, ReasonOptions, RunRules,
    infer_compressed,
};
use oxrdf::{NamedNode, Term};
use sparkles_core::id::Id;
use sparkles_core::index::{BLOCK_ROWS, Perm, pad};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use std::fmt::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PREFIXES: &str = "@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
";

/// A snapshot of the dataset `trig` on disk, its `indexes` unreadable.
fn damaged(trig: &str, indexes: &[&str]) -> (tempfile::TempDir, Arc<Snapshot>) {
    let (dir, store) = damaged_store(trig, indexes);
    (dir, store.snapshot())
}

/// The dataset `trig` on disk, its `damaged` indexes unreadable.
fn damaged_store(trig: &str, damaged: &[&str]) -> (tempfile::TempDir, Store) {
    let (dir, root) = built(trig);
    for index in damaged {
        // A single-graph store can supply GSPO's first column from metadata.
        // Damage every column so a lookup must read a broken frame.
        damage(&root, index, None);
    }
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    (dir, s)
}

/// Overwrite one block (offset and length) or the whole index of the closed dataset.
fn damage(root: &Path, index: &str, block: Option<(u64, usize)>) {
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    let path = root.join(current.trim()).join(format!("{index}.dat"));
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let size = f.metadata().unwrap().len();
    let (at, len) = block.unwrap_or((0, size as usize));
    assert!(len > 0 && at + len as u64 <= size, "{index} holds no block");
    f.write_all_at(&vec![255; len], at).unwrap();
}

/// The dataset `trig` on disk, with its index files built, and its directory.
fn built(trig: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let bulk = StoreOptions {
        // zero asks for the index builder. With any other threshold a short text goes to
        // the write-ahead log, and no read touches the index files.
        bulk_threshold: 0,
        // the damage below names the files of the flat layout
        build: sparkles_core::builder::BuildOptions::default()
            .with_index_format(sparkles_core::builder::IndexFormat::Flat),
        ..StoreOptions::default()
    };
    let s = Store::open(&root, bulk).unwrap();
    s.load(&[Source::from_bytes(
        format!("{PREFIXES}{trig}").into_bytes(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    drop(s);
    (dir, root)
}

fn resolved(store: &Store) -> anyhow::Result<Resolved> {
    let budget = Budget::unlimited();
    resolve_run(&store.snapshot(), &Inputs::default(), &budget, &|| Ok(()))
        .map(|(resolved, _)| resolved)
}

/// The errors of the reads that take a snapshot: the resolution of a pinned profile
/// choice, the inferences of a query or an export, and the reference of a parity check.
fn snapshot_errors(store: &Store) -> Vec<anyhow::Error> {
    let snap = || store.snapshot();
    let (rdfs, extras) = (Profile::Rdfs, Extras::default());
    let opts = ReasonOptions::default();
    let budget = Budget::unlimited();
    let ids = try_resolve(&snap(), &Inputs::default(), &|| Ok(()))
        .and_then(|resolved| resolved.try_ids(&snap()));
    [
        ids.map(drop),
        crate::infer_with_extras(snap(), &rdfs, &extras, &opts).map(drop),
        infer_compressed(snap(), &rdfs, &opts).map(drop),
        crate::infer_set_with_extras(snap(), &rdfs, &extras, &opts, &budget).map(drop),
    ]
    .into_iter()
    .map(Result::unwrap_err)
    .collect()
}

#[test]
fn an_unreadable_imported_graph_is_not_a_missing_one() {
    let data = "<urn:o> owl:imports <urn:import> .
<urn:import> { <urn:x> a <urn:C> . }";
    let (_dir, readable) = damaged_store(data, &[]);
    assert_eq!(
        resolved(&readable).unwrap().graphs,
        [GraphRef::Default, GraphRef::Named("urn:import".into())]
    );
    let (_dir, store) = damaged_store(data, &["gspo"]);
    let run = crate::materialize(&store, &Profile::Rdfs, &ReasonOptions::default());
    let mut errors = snapshot_errors(&store);
    errors.extend([resolved(&store).map(drop), run.map(drop)].map(Result::unwrap_err));
    for error in errors {
        assert!(
            format!("{error:#}").contains("testing the graph <urn:import> for quads"),
            "{error:#}"
        );
    }
}

/// The first block of the imported graph answers whether it has quads, and its last one,
/// which it shares with the graph after it, cannot be read.
#[test]
fn an_imported_graph_with_an_unreadable_last_block_fails_the_run() {
    let mut data = String::from("<urn:o> owl:imports <urn:import> .\n<urn:import> {\n");
    for i in 0..BLOCK_ROWS + 1_000 {
        writeln!(data, "<urn:s{i}> <urn:p> <urn:o> .").unwrap();
    }
    data.push_str("}\n<urn:z> { <urn:s> <urn:p> <urn:o> . }");
    let (_dir, root) = built(&data);
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    let snap = store.snapshot();
    let import = id(&snap, "urn:import");
    let index = snap.perm(Perm::Gspo);
    let (first, end) = index.key_block_range(&pad(&[import], 0), &pad(&[import], u64::MAX));
    assert!(end - first > 1, "the graph has one block");
    let last = &index.blocks[end - 1];
    assert_ne!(last.last[0], import, "the last block has no other graph");
    let (at, len) = (last.offset, last.col_len.iter().sum::<u32>() as usize);
    drop((snap, store));
    damage(&root, "gspo", Some((at, len)));

    let store = Store::open(&root, StoreOptions::default()).unwrap();
    let found = resolved(&store).unwrap();
    let import = GraphRef::Named("urn:import".into());
    assert_eq!(found.graphs, [GraphRef::Default, import]);
    let mut errors = vec![found.try_ids(&store.snapshot()).map(drop)];
    for request in [
        ProfileRequest::Explicit(Profile::Rdfs),
        ProfileRequest::Auto,
    ] {
        for dry_run in [false, true] {
            let opts = ReasonOptions {
                dry_run,
                ..Default::default()
            };
            let run = crate::materialize_request_incremental(
                &store,
                &request,
                &Extras::default(),
                Incremental::default(),
                &opts,
            );
            errors.push(run.map(drop));
        }
    }
    let runs = errors.into_iter().map(Result::unwrap_err);
    for error in runs.chain(snapshot_errors(&store)) {
        assert!(
            format!("{error:#}").contains("testing the graph <urn:import> for quads"),
            "{error:#}"
        );
    }
}

fn iri(i: &str) -> Term {
    Term::NamedNode(NamedNode::new_unchecked(i))
}

fn id(snap: &Snapshot, i: &str) -> u64 {
    snap.lookup_iri(i).unwrap_or_else(|| panic!("no {i}")).0
}

fn graph(snap: &Arc<Snapshot>) -> Graph {
    Graph::with_base(Arc::new(
        Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap(),
    ))
}

/// What a run of `rules` over the default graph of `trig` gives without its GSPO index,
/// after checking that the run over the readable dataset derives `derived` facts.
fn run_without_gspo(trig: &str, rules: &str, derived: usize) -> anyhow::Result<()> {
    let run = |snap: Arc<Snapshot>| {
        let terms = Terms::new(snap.clone());
        let parsed = crate::parse_rules(&format!("{PREFIXES}{rules}")).unwrap();
        let mut w = WorkingWarnings::new(&terms.budget());
        let rules = RunRules::new(&parsed, &terms, &mut w).unwrap();
        let mut g = graph(&snap);
        engine::run(&mut g, &rules, &terms, &limits(), None).map(|_| g.derived_len())
    };
    let (_dir, readable) = damaged(trig, &[]);
    assert_eq!(run(readable).unwrap(), derived, "{rules}");
    let (_dir, snap) = damaged(trig, &["gspo"]);
    run(snap).map(drop)
}

#[test]
fn a_negation_over_an_unreadable_index_fails_the_run() {
    let e = run_without_gspo(
        "<urn:x> <urn:p> <urn:y> ; <urn:q> <urn:z> .",
        "[r: (?x <urn:p> ?y), noValue(?x, <urn:q>) -> (?x <urn:r> ?y)]",
        0,
    )
    .expect_err("the rule must not fire on a fact it could not look up");
    assert!(
        format!("{e:#}").contains("reading the input graphs"),
        "{e:#}"
    );
}

#[test]
fn an_unreadable_list_fails_the_run() {
    let data = "<urn:x> <urn:p> ( <urn:a> <urn:b> ) .";
    for (rule, derived) in [
        (
            "[r: (?x <urn:p> ?l), listNotContains(?l, <urn:b>) -> (?x <urn:r> ?l)]",
            0,
        ),
        (
            "[r: (?x <urn:p> ?l), listContains(?l, <urn:b>) -> (?x <urn:r> ?l)]",
            1,
        ),
    ] {
        let e = run_without_gspo(data, rule, derived).expect_err(rule);
        assert!(
            format!("{e:#}").contains("reading the input graphs"),
            "{e:#}"
        );
    }
}

#[test]
fn graph_lookups_report_an_unreadable_index() {
    let data = "<urn:x> <urn:p> ( <urn:a> ) .";
    let (_dir, snap) = damaged(data, &["gspo"]);
    let g = graph(&snap);
    let terms = Terms::new(snap.clone());
    let (x, p) = (id(&snap, "urn:x"), id(&snap, "urn:p"));
    let mut memo = Memo::default();
    let hi = g.len();
    assert!(g.exists(&mut memo, Some(x), Some(p), None, hi).is_err());
    assert!(g.objects(&mut memo, x, p, hi).is_err());
    let list = g.list(
        &mut memo,
        x,
        terms.rdf_first,
        terms.rdf_rest,
        terms.rdf_nil,
        hi,
    );
    assert!(list.is_err(), "{list:?}");
}

const TRANSITIVE: &str = "@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
[t: (?p rdf:type owl:TransitiveProperty), (?x ?p ?y), (?y ?p ?z) -> (?x ?p ?z)]";

#[test]
fn an_unreadable_guard_is_not_an_inactive_operator() {
    let data = "<urn:p> a owl:TransitiveProperty . <urn:x> <urn:p> <urn:y> .";
    let governed = |indexes: &[&str]| {
        let (_dir, snap) = damaged(data, indexes);
        let terms = Terms::new(snap.clone());
        let rules = compiled(TRANSITIVE, &terms);
        let g = graph(&snap);
        let ops = DeletionOps::detect(
            &rules,
            &g,
            &terms,
            &Budget::unlimited(),
            None,
            &mut |_: u64| Ok(()),
        )
        .unwrap()
        .expect("a guarded transitive operator");
        ops.is_governed(id(&snap, "urn:p"), &g)
    };
    assert!(governed(&[]).unwrap());
    assert!(governed(&["gspo"]).is_err());
}

#[test]
fn a_revival_that_cannot_read_a_candidate_fails() {
    let (_dir, snap) = damaged(
        "<urn:x> <urn:p> <urn:y> . <urn:y> <urn:p> <urn:z> .",
        &["gspo"],
    );
    let terms = Terms::new(snap.clone());
    let rules = compiled("[r: (?x <urn:p> ?y) -> (?x <urn:p> ?y)]", &terms);
    let mut c = Closure::new(graph(&snap), terms).unwrap();
    let plans = Plans::new(&mut c.graph, &rules).unwrap();
    let asserted: Triple = [id(&snap, "urn:x"), id(&snap, "urn:p"), id(&snap, "urn:y")];
    let start = c.graph.len();
    let e = revive_overdeleted(
        &mut c,
        &rules,
        &plans,
        &limits(),
        start,
        &mut vec![asserted],
        &mut 0,
    )
    .expect_err("the store may hold the candidate");
    assert!(
        format!("{e:#}").contains("reading the input graphs"),
        "{e:#}"
    );
    assert_eq!(c.graph.derived_len(), 0);
}

#[test]
fn an_input_graph_that_cannot_be_counted_is_an_error() {
    // both graphs share one block, so the presence of each is read from it
    let data = "<urn:g1> { <urn:x> <urn:p> <urn:y> } <urn:g2> { <urn:x> <urn:p> <urn:z> }";
    let inputs = Inputs {
        data_graphs: vec![GraphRef::Named("urn:g1".into())],
        ..Inputs::default()
    };
    let resolve = |indexes: &[&str]| {
        let (_dir, snap) = damaged(data, indexes);
        resolve_ids_controlled(&snap, &inputs, None, None, &mut || Ok(())).map(|(ids, _)| ids.len())
    };
    assert_eq!(resolve(&[]).unwrap(), 1);
    assert!(resolve(&["gspo"]).is_err());
}

#[test]
fn equalities_report_an_unreadable_index() {
    let (_dir, snap) = damaged("<urn:a> owl:sameAs <urn:b> .", &["gspo"]);
    let c = infer_compressed(
        snap,
        &Profile::Rules("[r: (?x <urn:p> ?y) -> (?x <urn:q> ?y)]".into()),
        &ReasonOptions::default(),
    )
    .unwrap();
    assert!(c.same_as(&iri("urn:a"), &iri("urn:a")).unwrap());
    assert!(c.same_as(&iri("urn:a"), &iri("urn:b")).is_err());
    assert!(c.equiv_class(&iri("urn:a")).is_err());
}

#[test]
fn explaining_an_unreadable_fact_is_an_error() {
    let (_dir, snap) = damaged("<urn:x> <urn:p> <urn:y> .", &["gspo"]);
    let r = explain(
        &ExplainInput {
            snap,
            profile: &Profile::Rules("[r: (?x <urn:p> ?y) -> (?x <urn:q> ?y)]".into()),
            extras: &Extras::default(),
            inputs: &[Id::DEFAULT_GRAPH],
            inferred: None,
        },
        &[iri("urn:x"), iri("urn:p"), iri("urn:y")],
        &ExplainOptions::default(),
    );
    assert!(
        r.is_err(),
        "an asserted fact is not one without a derivation"
    );
}

#[test]
fn the_witnesses_of_an_unreadable_fact_are_an_error() {
    let data = "<urn:x> <urn:p> <urn:y> .";
    let report = |indexes: &[&str]| {
        let (_dir, snap) = damaged(data, indexes);
        let terms = Terms::new(snap.clone());
        let rules = compiled("[r: (?x <urn:q> ?y) -> (?x <urn:r> ?y)]", &terms);
        let mut c = Closure::new(graph(&snap), terms).unwrap();
        let w = Witnesses::build(&mut c, &rules, 4, &limits()).unwrap();
        let t = ["urn:x", "urn:p", "urn:y"].map(|i| id(&snap, i));
        let keys = t.map(|x| c.terms.key_of(x).unwrap());
        w.report_with_keys(&c, &t, &keys)
    };
    assert_eq!(report(&[]).unwrap().unwrap().witnesses.len(), 1);
    assert!(report(&["gspo", "spo", "pso", "pos"]).is_err());
}

/// The premise of a recorded derivation is looked up in the input graphs, so a derivation
/// whose premise cannot be read is an error, and not a fact without a derivation.
#[test]
fn a_recorded_derivation_with_an_unreadable_premise_is_an_error() {
    let derivation = |indexes: &[&str]| {
        let data = "<urn:x> <urn:p> <urn:y> . <urn:r> <urn:p> <urn:y> .";
        let (_dir, snap) = damaged(data, indexes);
        let terms = Terms::new(snap.clone());
        let rules = compiled("[r: (?x <urn:p> <urn:y>) -> (?x <urn:r> <urn:y>)]", &terms);
        let mut g = graph(&snap);
        // the derived fact and its record, as a run over the readable index leaves them
        let derived: Triple = ["urn:x", "urn:r", "urn:y"].map(|i| id(&snap, i));
        g.enable_records(rules.iter()).unwrap();
        g.add_batch([derived]);
        let row = g.position(&derived).unwrap();
        g.record_instance(row, 0, &[derived[0]]).unwrap();
        let c = Closure::new(g, terms).unwrap();
        let node = NamedNode::new_unchecked;
        let fact = oxrdf::Triple::new(node("urn:x"), node("urn:r"), node("urn:y"));
        recorded_derivation(&c, 1, &fact)
    };
    let found = derivation(&[]).unwrap().expect("a recorded derivation");
    assert_eq!(found.rule, "r");
    assert_eq!(found.bindings, [iri("urn:x")]);
    assert_eq!(found.premises.len(), 1);
    assert!(derivation(&["gspo"]).is_err(), "the premise is unreadable");
}
