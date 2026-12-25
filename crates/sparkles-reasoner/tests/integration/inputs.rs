//! Input graphs other than the default graph, and `owl:imports`: incremental runs against
//! full ones over random changes to several graphs, imports resolved in the dataset, by a
//! location mapping, and fetched from files and over HTTP.

use oxrdf::{GraphName, NamedNode, Quad, Term, Triple};
use sparkles_core::index::Perm;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_reasoner::{
    Cache, Extras, GraphRef, INFERRED_GRAPH, ImportMode, Incremental, Inputs, LocationMapping,
    Method, Profile, ReasonOptions, ReasonReport, fetch_imports, infer, materialize_incremental,
};
use std::collections::BTreeSet;

const EX: &str = "http://ex.org/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";

/// xorshift64*
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn iri(s: &str) -> NamedNode {
    NamedNode::new_unchecked(s)
}

/// A random triple over a small vocabulary.
fn random_triple(r: &mut Rng, owl: bool) -> Triple {
    let c = |r: &mut Rng| iri(&format!("{EX}C{}", r.below(6)));
    let p = |r: &mut Rng| iri(&format!("{EX}p{}", r.below(5)));
    let i = |r: &mut Rng| iri(&format!("{EX}i{}", r.below(10)));
    let v = |ns: &str, l: &str| iri(&format!("{ns}{l}"));
    let k = r.below(if owl { 13 } else { 10 });
    let (s, pr, o): (NamedNode, NamedNode, Term) = match k {
        0 => (c(r), v(RDFS, "subClassOf"), c(r).into()),
        1 => (p(r), v(RDFS, "subPropertyOf"), p(r).into()),
        2 => (p(r), v(RDFS, "domain"), c(r).into()),
        3 => (p(r), v(RDFS, "range"), c(r).into()),
        4 | 5 => (i(r), v(RDF, "type"), c(r).into()),
        6..=8 => (i(r), p(r), i(r).into()),
        9 => (i(r), p(r), oxrdf::Literal::from(r.below(4) as i64).into()),
        10 => (i(r), v(OWL, "sameAs"), i(r).into()),
        11 => (p(r), v(OWL, "inverseOf"), p(r).into()),
        _ => (
            p(r),
            v(RDF, "type"),
            v(OWL, ["TransitiveProperty", "SymmetricProperty"][r.below(2)]).into(),
        ),
    };
    Triple::new(s, pr, o)
}

fn graph_name(g: &str) -> GraphName {
    if g == "default" {
        GraphName::DefaultGraph
    } else {
        GraphName::NamedNode(iri(g))
    }
}

/// Insert and delete quads in one commit.
fn change(s: &Store, add: &[(Triple, &str)], del: &[(Triple, String)]) {
    let mut txn = s.write();
    let mut labels = Default::default();
    let q = |t: &Triple, g: &str| {
        Quad::new(
            t.subject.clone(),
            t.predicate.clone(),
            t.object.clone(),
            graph_name(g),
        )
    };
    for (t, g) in del {
        let q = txn.encode_quad(&q(t, g), &mut labels).unwrap();
        txn.delete(q).unwrap();
    }
    for (t, g) in add {
        let q = txn.encode_quad(&q(t, g), &mut labels).unwrap();
        txn.insert(q).unwrap();
    }
    txn.commit().unwrap();
}

/// Every quad outside the inferred graph, with its graph's name.
fn quads(s: &Store) -> Vec<(Triple, String)> {
    let snap = s.snapshot();
    let mut out = Vec::new();
    for k in snap.scan_keys(Perm::Gspo, &[]).unwrap() {
        let q = snap.quad_to_terms(&Perm::Gspo.to_quad(&k)).unwrap();
        let g = match &q.graph_name {
            GraphName::NamedNode(n) if n.as_str() == INFERRED_GRAPH => continue,
            GraphName::NamedNode(n) => n.as_str().to_string(),
            _ => "default".to_string(),
        };
        out.push((Triple::new(q.subject, q.predicate, q.object), g));
    }
    out.sort_by_key(|(t, g)| format!("{t} {g}"));
    out
}

fn inferred(s: &Store) -> BTreeSet<String> {
    let snap = s.snapshot();
    let Some(g) = snap.lookup_iri(INFERRED_GRAPH) else {
        return BTreeSet::new();
    };
    snap.scan_keys(Perm::Gspo, &[g.0])
        .unwrap()
        .iter()
        .map(|k| {
            let q = snap.quad_to_terms(&Perm::Gspo.to_quad(k)).unwrap();
            Triple::new(q.subject, q.predicate, q.object).to_string()
        })
        .collect()
}

fn opts(inputs: &Inputs) -> ReasonOptions {
    ReasonOptions {
        inputs: inputs.clone(),
        ..Default::default()
    }
}

/// What a full run would write now.
fn expected(s: &Store, p: &Profile, inputs: &Inputs) -> BTreeSet<String> {
    let (ts, _) = infer(s.snapshot(), p, &opts(inputs)).unwrap();
    ts.iter().map(|t| t.to_string()).collect()
}

fn run(
    s: &Store,
    p: &Profile,
    inputs: &Inputs,
    since: Option<u64>,
    cache: Option<&Cache>,
) -> ReasonReport {
    materialize_incremental(
        s,
        p,
        &Extras::default(),
        Incremental { since, cache },
        &opts(inputs),
    )
    .unwrap_or_else(|e| panic!("{e:#}"))
}

fn check(s: &Store, p: &Profile, inputs: &Inputs, r: &ReasonReport, what: &str) {
    let (got, want) = (inferred(s), expected(s, p, inputs));
    if got != want {
        panic!(
            "{what} ({:?}, {:?}): extra {:#?} missing {:#?}",
            r.method,
            r.fallback,
            got.difference(&want).collect::<Vec<_>>(),
            want.difference(&got).collect::<Vec<_>>()
        );
    }
    assert_eq!(r.inferred as usize, got.len(), "{what}: inferred count");
}

const ONTO: &str = "http://ex.org/onto";
const DATA2: &str = "http://ex.org/data2";
const OTHER: &str = "http://ex.org/other";
const GRAPHS: [&str; 4] = ["default", ONTO, DATA2, OTHER];

fn graph_inputs() -> Inputs {
    Inputs {
        data_graphs: vec![GraphRef::Default, GraphRef::Named(DATA2.into())],
        ontology_graphs: vec![GraphRef::Named(ONTO.into())],
        ..Default::default()
    }
}

/// Random changes to the input graphs and to a graph that is not one, often a triple
/// that another graph holds too, each followed by an incremental run checked against a
/// full one. Returns the (incremental, full) runs.
fn random_changes(
    s: &Store,
    p: &Profile,
    owl: bool,
    seed: u64,
    steps: usize,
    cache: Option<&Cache>,
) -> (usize, usize) {
    let inputs = graph_inputs();
    let mut r = Rng(seed);
    let first: Vec<(Triple, &str)> = (0..40)
        .map(|_| (random_triple(&mut r, owl), GRAPHS[r.below(4)]))
        .collect();
    change(s, &first, &[]);
    let rep = run(s, p, &inputs, None, cache);
    check(s, p, &inputs, &rep, "first run");
    assert_eq!(rep.inputs.as_ref().unwrap().graphs.len(), 3);
    let mut since = rep.receipt.unwrap().commit.seq;
    let (mut inc, mut full) = (0, 0);
    for step in 0..steps {
        let now = quads(s);
        let del: Vec<(Triple, String)> = (0..r.below(4))
            .filter(|_| !now.is_empty())
            .map(|_| now[r.below(now.len())].clone())
            .collect();
        let add: Vec<(Triple, &str)> = (0..r.below(5))
            .map(|_| {
                // a copy of a triple of another graph, or a new one
                let t = if !now.is_empty() && r.below(3) == 0 {
                    now[r.below(now.len())].0.clone()
                } else {
                    random_triple(&mut r, owl)
                };
                (t, GRAPHS[r.below(4)])
            })
            .collect();
        change(s, &add, &del);
        let rep = run(s, p, &inputs, Some(since), cache);
        match rep.method {
            Method::Incremental => inc += 1,
            Method::Full => full += 1,
        }
        check(s, p, &inputs, &rep, &format!("seed {seed} step {step}"));
        since = rep.receipt.unwrap().commit.seq;
    }
    (inc, full)
}

fn persistent() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("db"), StoreOptions::default()).unwrap();
    (dir, s)
}

#[test]
fn graph_sets_kept_in_memory() {
    for (p, owl) in [(Profile::Rdfs, false), (Profile::OwlRl, true)] {
        for seed in 1..6 {
            let s = Store::in_memory(StoreOptions::default());
            let cache = Cache::default();
            let (inc, full) = random_changes(&s, &p, owl, seed, 12, Some(&cache));
            assert!(inc > full, "{p}: {inc} incremental, {full} full");
        }
    }
}

#[test]
fn graph_sets_read_from_the_dataset() {
    for (p, owl) in [(Profile::Rdfs, false), (Profile::OwlRl, true)] {
        for seed in 1..4 {
            let (_d, s) = persistent();
            let (inc, full) = random_changes(&s, &p, owl, seed, 10, None);
            assert!(inc > full, "{p}: {inc} incremental, {full} full");
        }
    }
}

#[test]
fn graph_sets_kept_for_a_persistent_dataset() {
    for (p, owl) in [(Profile::Rdfs, false), (Profile::OwlRl, true)] {
        let (_d, s) = persistent();
        let cache = Cache::default();
        let (inc, full) = random_changes(&s, &p, owl, 7, 15, Some(&cache));
        assert!(inc > full, "{p}: {inc} incremental, {full} full");
    }
}

fn ttl(s: &Store, graph: Option<&str>, text: &str) {
    let text =
        format!("@prefix ex: <{EX}> . @prefix rdfs: <{RDFS}> . @prefix owl: <{OWL}> . {text}");
    s.load(&[Source::from_bytes(
        text.into_bytes(),
        RdfFormat::Turtle,
        graph.map(iri),
    )])
    .unwrap();
}

fn update(s: &Store, u: &str) {
    let u = format!("PREFIX ex: <{EX}> PREFIX rdfs: <{RDFS}> PREFIX owl: <{OWL}> {u}");
    sparkles_core::sparql::update::update(s, &u, &QueryOptions::default()).unwrap();
}

fn has(s: &Store, t: &str) -> bool {
    inferred(s).iter().any(|x| x == t)
}

const TOM_ANIMAL: &str =
    "<http://ex.org/tom> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Animal>";
const TOM_THING: &str =
    "<http://ex.org/tom> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Thing>";

/// The ontology in a named graph: its entailments go to the inferred graph, its own
/// triples stay in it, and changes to it are maintained incrementally.
#[test]
fn ontology_graph() {
    let s = Store::in_memory(StoreOptions::default());
    let cache = Cache::default();
    ttl(&s, Some(ONTO), "ex:Cat rdfs:subClassOf ex:Animal .");
    ttl(&s, None, "ex:tom a ex:Cat .");
    let inputs = Inputs {
        ontology_graphs: vec![GraphRef::Named(ONTO.into())],
        ..Default::default()
    };
    let rep = run(&s, &Profile::Rdfs, &inputs, None, Some(&cache));
    assert!(has(&s, TOM_ANIMAL));
    assert!(
        !inferred(&s)
            .iter()
            .any(|t| t.contains("subClassOf> <http://ex.org/Animal")
                && t.starts_with("<http://ex.org/Cat>"))
    );
    let since = rep.receipt.unwrap().commit.seq;
    update(
        &s,
        "INSERT DATA { GRAPH ex:onto { ex:Animal rdfs:subClassOf ex:Thing } }",
    );
    let rep = run(&s, &Profile::Rdfs, &inputs, Some(since), Some(&cache));
    assert_eq!(rep.method, Method::Incremental, "{:?}", rep.fallback);
    assert!(has(&s, TOM_THING));
    check(
        &s,
        &Profile::Rdfs,
        &inputs,
        &rep,
        "after the ontology changed",
    );
    // without the ontology graph the run reads another set: a full run
    let since = rep.receipt.unwrap().commit.seq;
    let rep = run(
        &s,
        &Profile::Rdfs,
        &Inputs::default(),
        Some(since),
        Some(&cache),
    );
    assert_eq!(rep.method, Method::Full);
    assert_eq!(
        rep.fallback.as_deref(),
        Some("the input graphs changed since the previous run")
    );
    assert!(!has(&s, TOM_ANIMAL));
}

#[test]
fn the_inferred_graph_is_never_an_input() {
    let s = Store::in_memory(StoreOptions::default());
    let inputs = Inputs {
        data_graphs: vec![GraphRef::Named(INFERRED_GRAPH.into())],
        ..Default::default()
    };
    let e = materialize_incremental(
        &s,
        &Profile::Rdfs,
        &Extras::default(),
        Incremental::default(),
        &opts(&inputs),
    )
    .unwrap_err();
    assert!(e.to_string().contains("cannot be an input"), "{e}");
}

/// `owl:imports` to graphs of the dataset, directly and through a location mapping;
/// a change of the import set runs in full, one inside an imported graph incrementally.
#[test]
fn imports_in_the_dataset() {
    let s = Store::in_memory(StoreOptions::default());
    let cache = Cache::default();
    ttl(
        &s,
        None,
        "<urn:o> owl:imports <http://ex.org/onto> . ex:tom a ex:Cat .",
    );
    ttl(&s, Some(ONTO), "ex:Cat rdfs:subClassOf ex:Animal .");
    let inputs = Inputs::default();
    let rep = run(&s, &Profile::Rdfs, &inputs, None, Some(&cache));
    let resolved = rep.inputs.clone().unwrap();
    assert_eq!(
        resolved.graphs,
        [GraphRef::Default, GraphRef::Named(ONTO.into())]
    );
    assert_eq!(resolved.imports[0].graph.as_deref(), Some(ONTO));
    assert!(has(&s, TOM_ANIMAL));
    // a change inside the imported graph
    let since = rep.receipt.unwrap().commit.seq;
    update(
        &s,
        "INSERT DATA { GRAPH ex:onto { ex:Animal rdfs:subClassOf ex:Thing } }",
    );
    let rep = run(&s, &Profile::Rdfs, &inputs, Some(since), Some(&cache));
    assert_eq!(rep.method, Method::Incremental, "{:?}", rep.fallback);
    assert!(has(&s, TOM_THING));
    // an import that does not resolve is a warning, and a new import set a full run
    let since = rep.receipt.unwrap().commit.seq;
    update(
        &s,
        "INSERT DATA { <urn:o> owl:imports <http://ex.org/missing> }",
    );
    let rep = run(&s, &Profile::Rdfs, &inputs, Some(since), Some(&cache));
    assert_eq!(rep.method, Method::Incremental, "{:?}", rep.fallback);
    assert!(
        rep.warnings.iter().any(|w| w.contains("did not resolve")),
        "{:?}",
        rep.warnings
    );
    let resolved = rep.inputs.as_ref().unwrap();
    let watched = resolved.watched();
    assert!(watched.contains(&GraphRef::Named(format!("{EX}missing"))));
    let fp = resolved.footprint();
    assert_eq!(fp.entries.len(), watched.len());
    let snap = s.snapshot();
    let rfp = fp.resolve(&snap);
    assert!(rfp.matches(&[
        sparkles_core::id::Id(1),
        sparkles_core::id::Id(2),
        sparkles_core::id::Id(3),
        sparkles_core::id::Id::DEFAULT_GRAPH,
    ]));
    let since = rep.receipt.unwrap().commit.seq;
    ttl(
        &s,
        Some("http://ex.org/missing"),
        "ex:Thing rdfs:subClassOf ex:Being .",
    );
    let rep = run(&s, &Profile::Rdfs, &inputs, Some(since), Some(&cache));
    assert_eq!(rep.method, Method::Full);
    assert_eq!(
        rep.fallback.as_deref(),
        Some("the input graphs changed since the previous run")
    );
    check(
        &s,
        &Profile::Rdfs,
        &inputs,
        &rep,
        "after the import resolved",
    );
    // imports ignored
    let none = Inputs {
        imports: ImportMode::None,
        ..Default::default()
    };
    let rep = run(&s, &Profile::Rdfs, &none, None, None);
    assert!(!has(&s, TOM_ANIMAL));
    assert!(rep.inputs.unwrap().imports.is_empty());
    // a location mapping to another graph name
    update(
        &s,
        "DELETE DATA { <urn:o> owl:imports <http://ex.org/onto> }",
    );
    update(
        &s,
        "INSERT DATA { <urn:o> owl:imports <http://purl.example/onto/v1> }",
    );
    let mapped = Inputs {
        location_mapping: LocationMapping {
            prefixes: [("http://purl.example/onto/v1".into(), ONTO.into())].into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let rep = run(&s, &Profile::Rdfs, &mapped, None, None);
    let r = rep.inputs.unwrap();
    let i = r.imports.iter().find(|i| i.iri.ends_with("/v1")).unwrap();
    assert_eq!(i.location.as_deref(), Some(ONTO));
    assert_eq!(i.graph.as_deref(), Some(ONTO));
    assert!(has(&s, TOM_ANIMAL));
}

#[test]
fn location_mappings() {
    let m: LocationMapping = serde_json::from_str(
        r#"[{"name": "http://a.example/x", "altName": "file:///x.ttl"},
            {"prefix": "http://a.example/", "altPrefix": "file:///a/"},
            {"prefix": "http://a.example/deep/", "altPrefix": "file:///deep/"}]"#,
    )
    .unwrap();
    assert_eq!(m.map("http://a.example/x"), "file:///x.ttl");
    assert_eq!(m.map("http://a.example/y"), "file:///a/y");
    assert_eq!(m.map("http://a.example/deep/z"), "file:///deep/z");
    assert_eq!(m.map("http://b.example/z"), "http://b.example/z");
    let jena = r#"@prefix lm: <http://jena.hpl.hp.com/2004/08/location-mapping#> .
        [] lm:mapping [ lm:name "http://a.example/x" ; lm:altName "file:///x.ttl" ] ,
                      [ lm:prefix "http://a.example/" ; lm:altPrefix "file:///a/" ] ,
                      [ lm:prefix "http://a.example/deep/" ; lm:altPrefix "file:///deep/" ] ."#;
    assert_eq!(
        LocationMapping::from_jena(jena.as_bytes(), RdfFormat::Turtle).unwrap(),
        m
    );
    let back: LocationMapping = serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
    assert_eq!(back, m);
}

/// Imports fetched from files: loaded into the graph of the import IRI once, found there
/// by later runs, and replaced on request.
#[test]
fn imports_fetched_from_files() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("onto.ttl");
    std::fs::write(
        &file,
        format!(
            "<{EX}Cat> <{RDFS}subClassOf> <{EX}Animal> . <urn:onto> <{OWL}imports> <{EX}more> ."
        ),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("more.ttl"),
        format!("<{EX}Animal> <{RDFS}subClassOf> <{EX}Thing> ."),
    )
    .unwrap();
    let s = Store::in_memory(StoreOptions::default());
    ttl(
        &s,
        None,
        "<urn:o> owl:imports <http://ex.org/onto> . ex:tom a ex:Cat .",
    );
    let base = format!("file://{}/", dir.path().display());
    let inputs = Inputs {
        imports: ImportMode::Fetch,
        location_mapping: LocationMapping {
            names: [
                (format!("{EX}onto"), format!("{base}onto.ttl")),
                (format!("{EX}more"), format!("{base}more.ttl")),
            ]
            .into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let q = QueryOptions::default();
    let f = fetch_imports(&s, &inputs, &[], &q).unwrap();
    assert_eq!(f.fetched, [format!("{EX}onto"), format!("{EX}more")]);
    let rep = run(&s, &Profile::Rdfs, &inputs, None, None);
    assert!(has(&s, TOM_ANIMAL) && has(&s, TOM_THING));
    assert_eq!(rep.inputs.unwrap().graphs.len(), 3);
    // a second fetch finds the copies
    let f = fetch_imports(&s, &inputs, &[], &q).unwrap();
    assert!(f.fetched.is_empty(), "{f:?}");
    // a refresh replaces a copy
    std::fs::write(&file, format!("<{EX}Cat> <{RDFS}subClassOf> <{EX}Pet> .")).unwrap();
    let f = fetch_imports(&s, &inputs, &[format!("{EX}onto")], &q).unwrap();
    assert_eq!(f.fetched, [format!("{EX}onto")]);
    run(&s, &Profile::Rdfs, &inputs, None, None);
    let pet =
        "<http://ex.org/tom> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Pet>";
    assert!(has(&s, pet) && !has(&s, TOM_ANIMAL));
    // a location that cannot be read is a warning
    update(
        &s,
        "INSERT DATA { <urn:o> owl:imports <http://ex.org/gone> }",
    );
    let mut gone = inputs.clone();
    gone.location_mapping
        .names
        .insert(format!("{EX}gone"), format!("{base}gone.ttl"));
    let f = fetch_imports(&s, &gone, &[], &q).unwrap();
    assert!(f.fetched.is_empty());
    assert!(f.warnings[0].contains("could not be fetched"), "{f:?}");
    // file loads the options refuse fail the fetch
    let refused = QueryOptions {
        file_loads: sparkles_core::sparql::FileLoads::Disabled,
        ..Default::default()
    };
    update(
        &s,
        "INSERT DATA { <urn:o> owl:imports <http://ex.org/third> }",
    );
    let mut third = inputs.clone();
    third
        .location_mapping
        .names
        .insert(format!("{EX}third"), format!("{base}more.ttl"));
    assert!(fetch_imports(&s, &third, &[], &refused).is_err());
}

#[test]
fn import_source_io_warns_but_write_io_is_fatal_even_on_refresh() {
    use sparkles_core::{Error, guard::Precondition};

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ontology.ttl");
    let store = Store::in_memory(StoreOptions::default());
    ttl(&store, None, "<urn:o> owl:imports <http://ex.org/onto> .");
    let iri = format!("{EX}onto");
    let mut inputs = Inputs {
        imports: ImportMode::Fetch,
        ..Default::default()
    };
    inputs
        .location_mapping
        .names
        .insert(iri.clone(), format!("file://{}", file.display()));
    let mut refuse = QueryOptions::default();
    refuse.write.precondition = Some(Precondition::new(|_| {
        Err(Error::Io(std::io::Error::other(
            "write precondition failed",
        )))
    }));
    let opts = QueryOptions::default();
    for refresh in [Vec::new(), vec![iri.clone()]] {
        let before = store.snapshot().commit;
        let report = fetch_imports(&store, &inputs, &refresh, &opts).unwrap();
        assert!(report.fetched.is_empty());
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(store.snapshot().commit, before);

        std::fs::write(&file, format!("<urn:s> <urn:p> {before} .")).unwrap();
        let error = fetch_imports(&store, &inputs, &refresh, &refuse).unwrap_err();
        assert!(
            matches!(error.downcast_ref::<Error>(), Some(Error::Io(e)) if e.to_string() == "write precondition failed"),
            "{error:?}"
        );
        assert_eq!(store.snapshot().commit, before);
        let report = fetch_imports(&store, &inputs, &refresh, &opts).unwrap();
        assert_eq!(report.fetched, std::slice::from_ref(&iri));
        std::fs::remove_file(&file).unwrap();
    }
}

/// An import fetched over HTTP, under the outbound policy: refused at a loopback address
/// by default, loaded once allowed.
#[test]
fn imports_fetched_over_http() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = format!("<{EX}Cat> <{RDFS}subClassOf> <{EX}Animal> .\n");
    let served = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let served2 = served.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let mut c = conn.unwrap();
            let mut buf = [0u8; 4096];
            let _ = c.read(&mut buf);
            served2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Type: application/n-triples\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let s = Store::in_memory(StoreOptions::default());
    ttl(
        &s,
        None,
        "<urn:o> owl:imports <http://ex.org/onto> . ex:tom a ex:Cat .",
    );
    let inputs = Inputs {
        imports: ImportMode::Fetch,
        location_mapping: LocationMapping {
            prefixes: [(EX.into(), format!("http://127.0.0.1:{port}/"))].into(),
            ..Default::default()
        },
        ..Default::default()
    };
    // the default policy refuses loopback
    let e = fetch_imports(&s, &inputs, &[], &QueryOptions::default()).unwrap_err();
    assert!(format!("{e:#}").contains("owl:imports"), "{e:#}");
    assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 0);
    let allowed = QueryOptions {
        outbound: sparkles_core::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let f = fetch_imports(&s, &inputs, &[], &allowed).unwrap();
    assert_eq!(f.fetched, [format!("{EX}onto")]);
    let rep = run(&s, &Profile::Rdfs, &inputs, None, None);
    assert!(has(&s, TOM_ANIMAL));
    let i = &rep.inputs.unwrap().imports[0];
    assert_eq!(i.graph.as_deref(), Some(ONTO));
    // the copy is in the dataset: no second request
    fetch_imports(&s, &inputs, &[], &allowed).unwrap();
    assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A stalled import document, whether its response never starts or stops in the middle of
/// its body, ends with each control of the request and of its write. The graph of a first
/// fetch stays absent and that of a refresh keeps its copy, the connection is closed, and
/// the next fetch succeeds.
#[test]
fn a_stalled_import_ends_with_the_controls_of_the_request_and_its_write() {
    use sparkles_core::Error;
    use sparkles_core::outbound::RequestBudget;
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Stop {
        Request,
        RequestDeadline,
        Write,
        WriteDeadline,
    }
    // read a GET to the end of its headers
    fn request(c: &mut std::net::TcpStream) {
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut bytes = Vec::new();
        let mut buf = [0u8; 4096];
        while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = c.read(&mut buf).unwrap();
            assert!(n > 0, "the request ended in its headers");
            bytes.extend_from_slice(&buf[..n]);
        }
    }
    let body = format!("<{EX}Cat> <{RDFS}subClassOf> <{EX}Animal> .\n");
    for headers in [false, true] {
        for refresh in [false, true] {
            for stop in [
                Stop::Request,
                Stop::RequestDeadline,
                Stop::Write,
                Stop::WriteDeadline,
            ] {
                let case = format!("headers={headers} refresh={refresh} {stop:?}");
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let port = listener.local_addr().unwrap().port();
                let (arrived, stalled) = channel();
                let (closed, peer_closed) = channel();
                let text = body.clone();
                // the first connection stalls until its peer closes it, and the second
                // gets the document
                let server = std::thread::spawn(move || {
                    let (mut c, _) = listener.accept().unwrap();
                    request(&mut c);
                    if !headers {
                        write!(
                            c,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/n-triples\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}<urn:cut",
                            text.len() + 4096
                        )
                        .unwrap();
                    }
                    arrived.send(()).unwrap();
                    let gone = match c.read(&mut [0u8; 64]) {
                        Ok(n) => n == 0,
                        Err(e) => e.kind() == std::io::ErrorKind::ConnectionReset,
                    };
                    closed.send(gone).unwrap();
                    let (mut c, _) = listener.accept().unwrap();
                    request(&mut c);
                    write!(
                        c,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/n-triples\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                        text.len()
                    )
                    .unwrap();
                });
                let s = Store::in_memory(StoreOptions::default());
                ttl(
                    &s,
                    None,
                    "<urn:o> owl:imports <http://ex.org/onto> . ex:tom a ex:Cat .",
                );
                if refresh {
                    ttl(&s, Some(ONTO), "ex:Cat rdfs:subClassOf ex:Old .");
                }
                let before = quads(&s);
                let inputs = Inputs {
                    imports: ImportMode::Fetch,
                    location_mapping: LocationMapping {
                        prefixes: [(EX.into(), format!("http://127.0.0.1:{port}/"))].into(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let names: Vec<String> = refresh.then(|| ONTO.to_string()).into_iter().collect();
                let plain = QueryOptions {
                    outbound: sparkles_core::outbound::OutboundPolicy {
                        allow_private: true,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let flag = Arc::new(AtomicBool::new(false));
                let mut o = plain.clone();
                let deadline = Some(Instant::now() + Duration::from_secs(1));
                match stop {
                    Stop::Request => o.cancel = Some(flag.clone()),
                    Stop::RequestDeadline => o.deadline = deadline,
                    Stop::Write => o.write.cancel = Some(flag.clone()),
                    Stop::WriteDeadline => o.write.deadline = deadline,
                }
                let (done, result) = channel();
                let (load, loading) = channel::<Arc<RequestBudget>>();
                std::thread::scope(|scope| {
                    let (s, inputs, names, o) = (&s, &inputs, &names, &o);
                    scope.spawn(move || {
                        // `fetch_imports`, with the budget that counts the bytes it reads
                        let fetched = sparkles_reasoner::inputs::fetch_imports_classified(
                            s,
                            inputs,
                            names.iter(),
                            o,
                            |_, update, opts| {
                                let _ = load.send(opts.outbound_budget.clone().unwrap());
                                sparkles_core::sparql::update::load_import(s, update, opts, None)
                                    .map(|_| ())
                            },
                        );
                        done.send(fetched.map(|(fetched, _)| fetched)).unwrap();
                    });
                    stalled.recv_timeout(Duration::from_secs(5)).unwrap();
                    let budget = loading.recv_timeout(Duration::from_secs(5)).unwrap();
                    let until = Instant::now() + Duration::from_secs(5);
                    while !headers && budget.bytes() == 0 {
                        assert!(Instant::now() < until, "{case}: no body byte was read");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    flag.store(true, Ordering::Release);
                    let e = result
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap_or_else(|_| panic!("{case}: the stalled fetch did not end"))
                        .unwrap_err();
                    let e = e.downcast_ref::<Error>();
                    assert!(
                        match stop {
                            Stop::RequestDeadline | Stop::WriteDeadline => {
                                matches!(e, Some(Error::Timeout))
                            }
                            Stop::Request | Stop::Write => matches!(e, Some(Error::Cancelled)),
                        },
                        "{case}: {e:?}"
                    );
                });
                assert!(
                    peer_closed.recv_timeout(Duration::from_secs(5)).unwrap(),
                    "{case}: the connection stayed open"
                );
                assert_eq!(quads(&s), before, "{case}");
                let fetched = fetch_imports(&s, &inputs, &names, &plain).unwrap();
                assert_eq!(fetched.fetched, [ONTO.to_string()], "{case}");
                assert!(
                    fetched.warnings.is_empty(),
                    "{case}: {:?}",
                    fetched.warnings
                );
                assert_ne!(quads(&s), before, "{case}");
                server.join().unwrap();
            }
        }
    }
}

/// F16 review finding F2: with several input graphs the rules see the facts graph by
/// graph, in the order the run resolves the graphs, as when the input was copied into
/// memory. Two graphs give `ex:l` different first members and different rests: the first
/// graph's win, whatever the ids of the terms and graphs, the order the graphs are named
/// in, repeats of a graph, triples held by both graphs and the number of threads.
#[test]
fn f16_graph_major_visitation() {
    let rules = Profile::Rules(format!(
        "@prefix ex: <{EX}>.
         [m: (?x ex:list ?l), listMember(?l, ?m) -> (?x ex:member ?m)]
         [e: (?x ex:list ?l), listEntry(?l, 0, ?m) -> (?x ex:entry ?m)]"
    ));
    let g1_text = "ex:s ex:list ex:l . ex:l rdf:first ex:z ; rdf:rest rdf:nil .";
    let g2_text = "ex:s ex:list ex:l . ex:l rdf:first ex:a ; rdf:rest ex:l2 .
                   ex:l2 rdf:first ex:b ; rdf:rest rdf:nil .";
    let with_rdf = |t: &str| format!("@prefix rdf: <{RDF}> . {t}");
    // the second graph and its terms are created first in one store, and both graphs
    // come in one load in the other
    let separate = Store::in_memory(StoreOptions::default());
    ttl(&separate, Some("http://ex.org/g2"), &with_rdf(g2_text));
    ttl(&separate, Some("http://ex.org/g1"), &with_rdf(g1_text));
    let together = Store::in_memory(StoreOptions::default());
    let trig = format!(
        "@prefix ex: <{EX}> . @prefix rdf: <{RDF}> . ex:g2 {{ {g2_text} }} ex:g1 {{ {g1_text} }}"
    );
    together
        .load(&[Source::from_bytes(trig.into_bytes(), RdfFormat::TriG, None)])
        .unwrap();
    let g = |n: &str| GraphRef::Named(format!("{EX}{n}"));
    let want: BTreeSet<String> = [
        format!("<{EX}s> <{EX}member> <{EX}z>"),
        format!("<{EX}s> <{EX}entry> <{EX}z>"),
    ]
    .into_iter()
    .collect();
    for (name, s) in [("separate", &separate), ("together", &together)] {
        for graphs in [
            vec![g("g1"), g("g2")],
            vec![g("g2"), g("g1")],
            vec![g("g2"), g("g1"), g("g2")],
        ] {
            for threads in [1, 4] {
                let o = ReasonOptions {
                    inputs: Inputs {
                        data_graphs: graphs.clone(),
                        ..Default::default()
                    },
                    threads: Some(threads),
                    ..Default::default()
                };
                let (ts, _) = infer(s.snapshot(), &rules, &o).unwrap();
                let got: BTreeSet<String> = ts.iter().map(|t| t.to_string()).collect();
                assert_eq!(got, want, "{name}, graphs {graphs:?}, {threads} threads");
            }
        }
    }
}

/// The import map wins over the graph an import names, a vocabulary resource comes last,
/// unreadable graphs count as absent, and the closure marks its cycles (spec U12).
#[test]
fn import_targets_and_closure() {
    use sparkles_reasoner::inputs::{ImportTargets, Via, resolve_closure};
    let s = Store::in_memory(StoreOptions::default());
    ttl(
        &s,
        Some("urn:a"),
        "<urn:a> owl:imports <urn:b>, <urn:mapped>, <http://v.org/ns>, <urn:missing>, <urn:hidden> .",
    );
    ttl(
        &s,
        Some("urn:b"),
        "<urn:b> owl:imports <urn:a> . ex:B a owl:Class .",
    );
    ttl(&s, Some("urn:mapped"), "ex:Wrong a owl:Class .");
    ttl(&s, Some("urn:local"), "ex:L a owl:Class .");
    ttl(
        &s,
        Some("urn:v1"),
        "<urn:v1> owl:imports <urn:missing> . ex:V1 a owl:Class .",
    );
    ttl(&s, Some("urn:v2"), "ex:V2 a owl:Class .");
    ttl(&s, Some("urn:secret"), "ex:S a owl:Class .");
    let mut t = ImportTargets::default();
    t.map.insert("urn:mapped".into(), "urn:local".into());
    t.map.insert("urn:hidden".into(), "urn:secret".into());
    t.resources.insert(
        "http://v.org/ns".into(),
        vec!["urn:v1".into(), "urn:empty".into(), "urn:v2".into()],
    );
    let inputs = Inputs {
        data_graphs: vec![GraphRef::Named("urn:a".into())],
        ..Inputs::default()
    };
    let snap = s.snapshot();
    let secret = snap.lookup_iri("urn:secret").unwrap();
    let readable = |g: sparkles_core::id::Id| g != secret;
    let (r, edges) = resolve_closure(&snap, &inputs, &readable, &t);
    let mut names: Vec<&str> = r.graphs.iter().map(|g| g.as_str()).collect();
    assert_eq!(names[0], "urn:a");
    names.sort();
    assert_eq!(names, ["urn:a", "urn:b", "urn:local", "urn:v1", "urn:v2"]);
    let edge = |from: &str, iri: &str| {
        edges
            .iter()
            .find(|e| e.from.as_str() == from && e.iri == iri)
            .unwrap_or_else(|| panic!("no edge {from} → {iri}: {edges:?}"))
    };
    assert_eq!(edge("urn:a", "urn:b").via, Some(Via::Graph));
    assert!(edge("urn:a", "urn:b").cycle);
    assert!(edge("urn:b", "urn:a").cycle);
    let m = edge("urn:a", "urn:mapped");
    assert_eq!(
        (m.graphs.as_slice(), m.via),
        (&["urn:local".to_string()][..], Some(Via::Map))
    );
    assert!(!m.cycle);
    // a second importer of an import already followed gets its own edge
    assert!(edge("urn:v1", "urn:missing").graphs.is_empty());
    let v = edge("urn:a", "http://v.org/ns");
    assert_eq!(v.via, Some(Via::Resource));
    assert_eq!(v.graphs, ["urn:v1", "urn:v2"]);
    for iri in ["urn:missing", "urn:hidden"] {
        let e = edge("urn:a", iri);
        assert!(e.graphs.is_empty() && e.via.is_none(), "{e:?}");
    }
    assert!(!format!("{edges:?}{:?}", r.warnings).contains("secret"));
    // without targets the read resolves as resolve_readable does
    let plain = sparkles_reasoner::inputs::resolve_readable(&snap, &inputs, &readable);
    let (same, _) = resolve_closure(&snap, &inputs, &readable, &ImportTargets::default());
    assert_eq!(plain, same);
    assert_ne!(t.digest(), ImportTargets::default().digest());
}

/// A configured graph the caller cannot read gives the warnings of a missing one, so the
/// answer does not say whether it holds quads.
#[test]
fn an_unreadable_input_graph_reads_as_a_missing_one() {
    use sparkles_reasoner::inputs::{resolve_readable, resolve_readable_iri};
    let s = Store::in_memory(StoreOptions::default());
    ttl(&s, Some("urn:secret"), "ex:S a owl:Class .");
    ttl(&s, Some("urn:open"), "ex:O a owl:Class .");
    let snap = s.snapshot();
    let open = snap.lookup_iri("urn:open").unwrap();
    let warnings = |name: &str| {
        let inputs = Inputs {
            data_graphs: vec![GraphRef::Named(name.into())],
            ..Inputs::default()
        };
        let by_id = resolve_readable(&snap, &inputs, &|g| g == open).warnings;
        let by_iri = resolve_readable_iri(&snap, &inputs, &|g| g.as_str() == "urn:open").warnings;
        assert_eq!(by_id, by_iri, "{name}");
        by_id
    };
    let missing = warnings("urn:missing");
    assert_eq!(missing, ["the input graph <urn:missing> is empty"]);
    assert_eq!(
        warnings("urn:secret"),
        ["the input graph <urn:secret> is empty"]
    );
    assert!(warnings("urn:open").is_empty());
}

/// An import past the traversal bound keeps its closure edge, unresolved, and the warning
/// says it was not followed (spec U12).
#[test]
fn imports_past_the_bound_keep_their_edges() {
    use sparkles_reasoner::inputs::{ImportTargets, MAX_IMPORTS, resolve_closure};
    let s = Store::in_memory(StoreOptions::default());
    let n = MAX_IMPORTS + 1;
    let objects: Vec<String> = (0..n).map(|i| format!("<urn:i:{i}>")).collect();
    ttl(
        &s,
        Some("urn:a"),
        &format!("<urn:a> owl:imports {} .", objects.join(", ")),
    );
    let inputs = Inputs {
        data_graphs: vec![GraphRef::Named("urn:a".into())],
        ..Inputs::default()
    };
    let snap = s.snapshot();
    let (r, edges) = resolve_closure(&snap, &inputs, &|_| true, &ImportTargets::default());
    assert_eq!(edges.len(), n, "{edges:?}");
    assert_eq!(r.imports.len(), MAX_IMPORTS);
    let past: Vec<_> = edges
        .iter()
        .filter(|e| !r.imports.iter().any(|i| i.iri == e.iri))
        .collect();
    assert_eq!(past.len(), 1);
    assert!(past[0].graphs.is_empty() && past[0].via.is_none());
    assert!(
        r.warnings.iter().any(|w| w.contains("were not followed")),
        "{:?}",
        r.warnings
    );
}

/// A strict resolution reports an index error while scanning the `owl:imports`
/// statements, where a lenient one reads the scan as empty; an import that resolves to no
/// graph is a warning in both.
#[cfg(unix)]
#[test]
fn a_strict_closure_reports_an_unreadable_imports_scan() {
    use sparkles_reasoner::inputs::{ImportTargets, resolve_closure, try_resolve_closure};
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = Store::open(
        &root,
        StoreOptions {
            bulk_threshold: 1,
            // the test damages a Format 5 permutation file
            build: sparkles_core::builder::BuildOptions::default()
                .with_index_format(sparkles_core::builder::IndexFormat::Format5),
            ..StoreOptions::default()
        },
    )
    .unwrap();
    ttl(
        &s,
        Some("urn:a"),
        "<urn:a> owl:imports <urn:b>, <urn:missing> . ex:A a owl:Class .",
    );
    ttl(&s, Some("urn:b"), "ex:B a owl:Class .");
    let inputs = Inputs {
        data_graphs: vec![GraphRef::Named("urn:a".into())],
        ..Inputs::default()
    };
    let t = ImportTargets::default();
    let all = |_: sparkles_core::id::Id| true;
    let names = |r: &sparkles_reasoner::inputs::Resolved| {
        let mut n: Vec<String> = r.graphs.iter().map(|g| g.as_str().to_string()).collect();
        n.sort();
        n
    };
    // the healthy store: both resolutions follow the import and warn of the missing one
    let healthy = s.snapshot();
    let (strict, _) = try_resolve_closure(&healthy, &inputs, &all, &t, &|| Ok(())).unwrap();
    let (lenient, _) = resolve_closure(&healthy, &inputs, &all, &t);
    assert_eq!(names(&strict), ["urn:a", "urn:b"]);
    assert_eq!(strict, lenient);
    assert!(
        strict.warnings.iter().any(|w| w.contains("urn:missing")),
        "{:?}",
        strict.warnings
    );
    // the first block of the POS index, which the imports scan reads, becomes unreadable;
    // the store is opened again so that no block of it is cached
    drop(healthy);
    drop(s);
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    let pos = root.join(current.trim()).join("pos.dat");
    let f = std::fs::OpenOptions::new().write(true).open(&pos).unwrap();
    f.write_all_at(&[255; 4], 0).unwrap();
    f.sync_all().unwrap();
    drop(f);
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    let damaged = s.snapshot();
    // graph presence does not read POS, so it still finds the input graph
    assert!(
        GraphRef::Named("urn:a".into())
            .try_id(&damaged)
            .unwrap()
            .is_some()
    );
    let e = try_resolve_closure(&damaged, &inputs, &all, &t, &|| Ok(()))
        .expect_err("the strict resolution reports the scan error");
    assert!(format!("{e:#}").contains("owl:imports"), "{e:#}");
    // the lenient resolution reads the scan as empty and follows no import
    let (lenient, _) = resolve_closure(&damaged, &inputs, &all, &t);
    assert_eq!(names(&lenient), ["urn:a"]);
}

#[test]
fn ontology_policy_normalizes_mappings_skips_and_processing() {
    let mut inputs = Inputs::default();
    inputs.apply_ont_policy(br##"<?xml version="1.0"?>
    <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
      xmlns:dm="http://jena.hpl.hp.com/schemas/2003/03/ont-manager#"
      xmlns:lm="http://jena.hpl.hp.com/2004/08/location-mapping#">
      <dm:OntologySpec><dm:publicURI rdf:resource="urn:a"/><dm:altURL rdf:resource="urn:copy"/></dm:OntologySpec>
      <dm:DocumentManagerPolicy><dm:processImports>false</dm:processImports><dm:cacheModels>true</dm:cacheModels></dm:DocumentManagerPolicy>
      <rdf:Description><lm:prefix>urn:source:</lm:prefix><lm:altPrefix>urn:local:</lm:altPrefix></rdf:Description>
      <dm:OntologySpec><dm:publicURI rdf:resource="urn:incomplete"/></dm:OntologySpec>
    </rdf:RDF>"##,RdfFormat::RdfXml).unwrap();
    assert_eq!(inputs.imports, ImportMode::None);
    assert_eq!(inputs.location_mapping.map("urn:a"), "urn:copy");
    assert_eq!(
        inputs.location_mapping.map("urn:source:abc"),
        "urn:local:abc"
    );
    assert_eq!(inputs.policy_warnings.len(), 2);
    let doc = br#"@prefix dm: <http://jena.hpl.hp.com/schemas/2003/03/ont-manager#> .
        [] dm:processImports true ; dm:ignoreImport <urn:skip> .
        [] dm:publicURI <urn:a> ; dm:altURL <urn:other> ."#;
    inputs.apply_ont_policy(doc, RdfFormat::Turtle).unwrap();
    assert_eq!(inputs.imports, ImportMode::Dataset);
    assert_eq!(inputs.location_mapping.map("urn:a"), "urn:copy");
    assert!(inputs.skip_imports.contains("urn:skip"));
    assert_eq!(
        serde_json::from_value::<Inputs>(serde_json::to_value(&inputs).unwrap()).unwrap(),
        inputs
    );
    let old: Inputs = serde_json::from_str("{}").unwrap();
    assert_eq!(old, Inputs::default());
    assert_eq!(old.max_imports, 100);
}

#[test]
fn anonymous_policy_mapping_warnings_are_stable_across_reruns() {
    let policy = br#"@prefix dm: <http://jena.hpl.hp.com/schemas/2003/03/ont-manager#> .
        [] dm:publicURI <urn:missing> .
        [] dm:publicURI <urn:complete> ; dm:altURL <urn:copy> .
        <urn:named> dm:altURL <urn:orphan> ."#;
    let mut inputs = Inputs::default();
    for _ in 0..2 {
        inputs.apply_ont_policy(policy, RdfFormat::Turtle).unwrap();
        assert_eq!(inputs.location_mapping.map("urn:complete"), "urn:copy");
        assert_eq!(
            inputs.policy_warnings,
            [
                "ontPolicy ignored <urn:named>: expected absolute publicURI and altURL",
                "ontPolicy ignored an anonymous mapping entry: expected absolute publicURI and altURL",
            ]
        );
    }
}

#[test]
fn skipped_imports_take_no_slots_and_neither_iri_nor_location_is_watched() {
    let store = Store::in_memory(StoreOptions::default());
    update(
        &store,
        "INSERT DATA { <urn:o> owl:imports <urn:a>, <urn:b> . GRAPH <urn:b> { <urn:b> owl:imports <urn:c> } }",
    );
    let mut inputs = Inputs {
        max_imports: 1,
        skip_imports: ["urn:a".to_string()].into(),
        ..Default::default()
    };
    inputs
        .location_mapping
        .names
        .insert("urn:a".into(), "urn:mapped".into());
    let r = sparkles_reasoner::inputs::resolve(&store.snapshot(), &inputs);
    assert_eq!(
        r.watched(),
        [GraphRef::Default, GraphRef::Named("urn:b".into())]
    );
    assert_eq!(r.imports.len(), 1);
    assert!(r.warnings.iter().any(|w| w.contains("more than 1 imports")));
    inputs.max_imports = 2;
    let r = sparkles_reasoner::inputs::resolve(&store.snapshot(), &inputs);
    assert_eq!(r.imports.len(), 2);
    assert!(r.watched().contains(&GraphRef::Named("urn:c".into())));
    inputs.max_imports = 0;
    assert!(
        sparkles_reasoner::inputs::resolve(&store.snapshot(), &inputs)
            .imports
            .is_empty()
    );
}
