//! Incremental maintenance of query sources: a commit outside the query's footprint
//! runs nothing, a commit a subject-local query can scope reconciles only the pairs it
//! names, and every other commit runs the full pass. Each case ends with the vectors of
//! a store that embedded the same data with one full pass.

use super::*;
use crate::sparql::QueryOptions;
use crate::store::StoreOptions;
use crate::vector::embed::mock::MockProvider;
use std::cell::Cell;

thread_local! {
    /// Runs of query sources on this thread: `[full, bound to a subject]`.
    pub(super) static QUERY_RUNS: Cell<[u64; 2]> = const { Cell::new([0, 0]) };
}

const EMB: &str = "http://example.org/emb";
const DIM: usize = 8;
const PREFIXES: &str = "PREFIX ex: <http://example.org/> ";

fn runs() -> [u64; 2] {
    QUERY_RUNS.with(Cell::get)
}

fn env() -> Environment {
    Environment {
        outbound: crate::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A store embedding the solutions of `query`, with the updates it has run.
struct Harness {
    mock: MockProvider,
    s: Store,
    query: String,
    opts: StoreOptions,
    updates: Vec<String>,
}

impl Harness {
    fn new(query: &str) -> Harness {
        Harness::with(query, StoreOptions::default())
    }

    fn with(query: &str, opts: StoreOptions) -> Harness {
        let mock = MockProvider::start(DIM);
        let query = format!("{PREFIXES}{query}");
        let s = Harness::store(&mock, &query, opts.clone());
        Harness {
            mock,
            s,
            query,
            opts,
            updates: Vec::new(),
        }
    }

    fn store(mock: &MockProvider, query: &str, opts: StoreOptions) -> Store {
        let s = Store::in_memory(opts);
        s.set_embedding_environment(Some(env()));
        let mut c = VectorIndexConfig::new(EMB, DIM);
        let mut e = EmbeddingConfig::new(&mock.url(), "mock-model");
        e.max_retries = 0;
        e.query = Some(query.to_string());
        c.embedding = Some(e);
        s.create_vector_index("docs", c).unwrap();
        s
    }

    fn run(&mut self, u: &str) {
        let u = format!("{PREFIXES}{u}");
        crate::sparql::update::update(&self.s, &u, &QueryOptions::default()).unwrap();
        self.updates.push(u);
    }

    fn embed(&self) {
        self.s.embed_until_idle(Duration::from_secs(30)).unwrap();
        let st = self.s.embedding_status("docs").unwrap();
        assert_eq!(st.state, "idle");
        assert_eq!(st.applied_seq, self.s.snapshot().commit);
    }

    /// Whether a full pass waits, and the pairs queued as `(subject, graph)` strings.
    fn pending(&self) -> (bool, Vec<(String, String)>) {
        let snap = self.s.snapshot();
        let works = self.s.embed.works.lock();
        let w = works.get("docs").unwrap();
        let label = |n: &Node| {
            n.id(&snap)
                .and_then(|id| {
                    if id == Id::DEFAULT_GRAPH {
                        return Some("default".to_string());
                    }
                    snap.term(id).map(|t| t.to_string())
                })
                .unwrap_or_default()
        };
        let mut queued: Vec<(String, String)> = w
            .queue
            .iter()
            .map(|(p, _)| (label(&p.0), label(&p.1)))
            .collect();
        queued.sort();
        (w.pass.is_some(), queued)
    }

    /// Every vector of the index, as `(graph, subject, vector)`.
    fn dump(s: &Store) -> Vec<(String, String, String)> {
        let q = format!(
            "SELECT ?g ?s ?v WHERE {{ {{ ?s <{EMB}> ?v }} UNION {{ GRAPH ?g {{ ?s <{EMB}> ?v }} }} }}"
        );
        let r = crate::sparql::query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
        let show = |t: &Option<Term>| t.as_ref().map(|t| t.to_string()).unwrap_or_default();
        let mut out: Vec<_> = r
            .rows()
            .unwrap()
            .iter()
            .map(|row| {
                let v = row.values();
                (show(&v[0]), show(&v[1]), show(&v[2]))
            })
            .collect();
        out.sort();
        out
    }

    /// The vectors equal those of a new store that ran the same updates and embedded
    /// them with one full pass; returns how many there are.
    fn parity(&self) -> usize {
        let saved = runs();
        let mock = MockProvider::start(DIM);
        let fresh = Harness::store(&mock, &self.query, self.opts.clone());
        for u in &self.updates {
            crate::sparql::update::update(&fresh, u, &QueryOptions::default()).unwrap();
        }
        fresh.embed_until_idle(Duration::from_secs(30)).unwrap();
        let (got, want) = (Harness::dump(&self.s), Harness::dump(&fresh));
        assert_eq!(got, want);
        QUERY_RUNS.with(|c| c.set(saved));
        got.len()
    }

    fn vectors(&self, subject: &str) -> usize {
        let s = format!("<http://example.org/{subject}>");
        Harness::dump(&self.s)
            .iter()
            .filter(|(_, x, _)| *x == s)
            .count()
    }
}

fn ex(local: &str) -> String {
    format!("<http://example.org/{local}>")
}

fn pair(s: &str) -> (String, String) {
    (ex(s), "default".into())
}

#[test]
fn commits_outside_the_footprint_run_nothing() {
    for query in [
        // subject-local
        "SELECT ?s ?text WHERE { ?s ex:title ?text }",
        // wide, so a commit inside the footprint runs the full pass
        "SELECT ?s ?text WHERE { ?s ex:author ?a . ?a ex:name ?text }",
        // one graph
        "SELECT ?s ?text WHERE { GRAPH ex:g1 { ?s ex:title ?text } }",
    ] {
        let mut h = Harness::new(query);
        h.run(
            "INSERT DATA { ex:a ex:title \"Dune\" ; ex:author ex:p . ex:p ex:name \"Herbert\" \
             GRAPH ex:g1 { ex:a ex:title \"Dune\" } }",
        );
        h.embed();
        let before = (runs(), h.mock.state().requests, Harness::dump(&h.s));
        assert!(!before.2.is_empty(), "{query}");
        // another predicate, another graph, and a commit that changes nothing
        h.run("INSERT DATA { ex:a ex:other \"x\" . ex:b ex:unrelated ex:c }");
        h.run("INSERT DATA { GRAPH ex:g2 { ex:z ex:other \"y\" } }");
        h.run("DELETE DATA { ex:nobody ex:title \"never there\" }");
        if query.contains("GRAPH") {
            h.run("INSERT DATA { GRAPH ex:g2 { ex:b ex:title \"elsewhere\" } }");
        }
        assert_eq!(h.pending(), (false, vec![]), "{query}");
        let st = h.s.embedding_status("docs").unwrap();
        assert_eq!(st.applied_seq, h.s.snapshot().commit, "{query}");
        h.embed();
        assert_eq!(runs(), before.0, "{query}");
        assert_eq!(h.mock.state().requests, before.1, "{query}");
        assert_eq!(Harness::dump(&h.s), before.2, "{query}");
        h.parity();
    }
}

#[test]
fn subject_local_changes_reconcile_only_their_subjects() {
    let mut h = Harness::new(
        "SELECT ?s ?text WHERE { ?s ex:title ?t OPTIONAL { ?s ex:year ?y } \
         FILTER NOT EXISTS { ?s ex:hidden true } \
         BIND(CONCAT(?t, \" (\", COALESCE(STR(?y), \"?\"), \")\") AS ?text) }",
    );
    let data: String = (0..20)
        .map(|i| format!("ex:n{i} ex:title \"Title {i}\" ; ex:year {} . ", 1900 + i))
        .collect();
    h.run(&format!("INSERT DATA {{ {data} }}"));
    h.embed();
    assert_eq!(h.parity(), 20);
    let before = runs();

    // an insert, an update, a deletion of the last matching quad, a filter and an
    // optional part
    h.run(
        "INSERT DATA { ex:new ex:title \"New\" } ; \
         DELETE DATA { ex:n2 ex:title \"Title 2\" } ; INSERT DATA { ex:n2 ex:title \"Renamed\" } ; \
         DELETE DATA { ex:n3 ex:title \"Title 3\" } ; \
         INSERT DATA { ex:n4 ex:hidden true } ; \
         DELETE DATA { ex:n5 ex:year 1905 }",
    );
    let mut want: Vec<_> = ["new", "n2", "n3", "n4", "n5"].map(pair).to_vec();
    want.sort();
    assert_eq!(h.pending(), (false, want));
    h.embed();
    let after = runs();
    assert_eq!(after[0], before[0], "no full run");
    // a bound run per pair in its batch (and none for the 16 others)
    assert_eq!(after[1] - before[1], 5);
    assert_eq!(h.vectors("n3"), 0);
    assert_eq!(h.vectors("n4"), 0);
    assert_eq!(h.vectors("new"), 1);
    assert_eq!(h.parity(), 19);

    // the last quad of a subject goes, then comes back
    h.run("DELETE WHERE { ex:n6 ?p ?o }");
    assert_eq!(h.pending(), (false, vec![pair("n6")]));
    h.embed();
    assert_eq!(h.vectors("n6"), 0);
    h.run("INSERT DATA { ex:n6 ex:title \"Back\" }");
    h.embed();
    assert_eq!(h.vectors("n6"), 1);
    assert_eq!(runs()[0], before[0], "no full run");
    h.parity();
}

#[test]
fn inverse_and_graph_scoped_shapes() {
    // the subject in object position: a citing quad changes its object's text
    let mut h = Harness::new(
        "SELECT ?s (GROUP_CONCAT(?l; separator=\",\") AS ?text) WHERE { \
         ?c ex:cites ?s . ?c ex:label ?l } GROUP BY ?s",
    );
    // wide (the label is read from ?c), so it keeps the full pass
    assert!(
        h.s.embed.works.lock()["docs"]
            .query_scope
            .as_ref()
            .unwrap()
            .local
            .is_none()
    );
    h.run("INSERT DATA { ex:p1 ex:cites ex:a ; ex:label \"one\" }");
    h.embed();
    h.parity();

    let mut h = Harness::new(
        "SELECT ?s (GROUP_CONCAT(?c; separator=\",\") AS ?text) WHERE { \
         SELECT ?s (STR(?x) AS ?c) WHERE { ?x ex:cites ?s } } GROUP BY ?s",
    );
    h.run("INSERT DATA { ex:p1 ex:cites ex:a . ex:p2 ex:cites ex:b }");
    h.embed();
    let before = runs();
    h.run("INSERT DATA { ex:p3 ex:cites ex:a . ex:p3 ex:cites \"a literal\" }");
    // the literal object names no subject, and ex:cites never decides its subject
    assert_eq!(h.pending(), (false, vec![pair("a")]));
    h.embed();
    assert_eq!(runs()[0], before[0]);
    assert_eq!(h.parity(), 2);

    // ?g from GRAPH ?g: a quad reaches its own graph's pair only
    let mut h = Harness::new("SELECT ?s ?text ?g WHERE { GRAPH ?g { ?s ex:title ?text } }");
    h.run(
        "INSERT DATA { GRAPH ex:g1 { ex:a ex:title \"one\" } GRAPH ex:g2 { ex:a ex:title \"two\" } }",
    );
    h.embed();
    assert_eq!(h.parity(), 2);
    let before = runs();
    h.run("DELETE DATA { GRAPH ex:g1 { ex:a ex:title \"one\" } } ; INSERT DATA { GRAPH ex:g1 { ex:a ex:title \"uno\" } }");
    assert_eq!(h.pending(), (false, vec![(ex("a"), ex("g1"))]));
    h.embed();
    assert_eq!(runs()[0], before[0]);
    assert_eq!(h.parity(), 2);
    h.run("DELETE DATA { GRAPH ex:g2 { ex:a ex:title \"two\" } }");
    assert_eq!(h.pending(), (false, vec![(ex("a"), ex("g2"))]));
    h.embed();
    assert_eq!(h.parity(), 1);
}

#[test]
fn any_predicate_of_the_subject_is_scoped_not_skipped() {
    let mut h =
        Harness::new("SELECT ?s ?text WHERE { ?s ?p ?text FILTER(?p IN (ex:title, ex:body)) }");
    h.run("INSERT DATA { ex:a ex:title \"A\" . ex:b ex:body \"B\" }");
    h.embed();
    let before = runs();
    h.run("INSERT DATA { ex:c ex:other \"x\" . ex:a ex:body \"more\" }");
    assert_eq!(h.pending(), (false, vec![pair("a"), pair("c")]));
    h.embed();
    assert_eq!(runs()[0], before[0]);
    assert_eq!(h.parity(), 3);
}

#[test]
fn vectors_changed_by_hand_reconcile_their_pair() {
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:author ?a . ?a ex:name ?text }");
    h.run("INSERT DATA { ex:a ex:author ex:p . ex:p ex:name \"Herbert\" }");
    h.embed();
    let before = runs();
    h.run(&format!("DELETE WHERE {{ ex:a <{EMB}> ?v }}"));
    assert_eq!(h.vectors("a"), 0);
    assert_eq!(h.pending(), (false, vec![pair("a")]));
    h.embed();
    assert_eq!(runs()[0], before[0]);
    assert_eq!(h.vectors("a"), 1);
    h.parity();
}

#[test]
fn wide_shapes_fall_back_to_the_full_pass() {
    for (query, data, change) in [
        (
            "SELECT ?s ?text WHERE { ?s ex:author ?a . ?a ex:name ?text }",
            "ex:a ex:author ex:p . ex:p ex:name \"Herbert\"",
            "DELETE DATA { ex:p ex:name \"Herbert\" } ; INSERT DATA { ex:p ex:name \"Frank\" }",
        ),
        (
            "SELECT ?s ?text WHERE { ?s ex:title ?text MINUS { ?o ex:banned ?text } }",
            "ex:a ex:title \"Dune\" . ex:b ex:title \"Emma\"",
            "INSERT DATA { ex:z ex:banned \"Dune\" }",
        ),
        (
            "SELECT ?s ?text WHERE { ?s ex:link ?o . ?o ?p ?text }",
            "ex:a ex:link ex:o . ex:o ex:name \"Linked\"",
            "INSERT DATA { ex:o ex:alias \"Other\" }",
        ),
    ] {
        let mut h = Harness::new(query);
        h.run(&format!("INSERT DATA {{ {data} }}"));
        h.embed();
        h.parity();
        let before = runs();
        let had = Harness::dump(&h.s);
        h.run(change);
        let (pass, _) = h.pending();
        assert!(pass, "{query}");
        h.embed();
        assert_eq!(runs()[0], before[0] + 1, "{query}");
        h.parity();
        // the change reached a subject only the full pass could find
        assert_ne!(Harness::dump(&h.s), had, "{query}");
    }
}

#[test]
fn large_commits_and_bulk_loads_fall_back_to_the_full_pass() {
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:title ?text }");
    h.embed();
    let data: String = (0..=MAX_QUERY_PAIRS)
        .map(|i| format!("ex:n{i} ex:title \"t{i}\" . "))
        .collect();
    h.run(&format!("INSERT DATA {{ {data} }}"));
    let (pass, queued) = h.pending();
    assert!(pass);
    assert!(queued.is_empty());
    h.embed();
    assert_eq!(h.parity(), MAX_QUERY_PAIRS + 1);

    let opts = StoreOptions {
        bulk_threshold: 10,
        ..Default::default()
    };
    let h = Harness::with("SELECT ?s ?text WHERE { ?s ex:title ?text }", opts);
    h.embed();
    let before = runs();
    let nt: String = (0..50)
        .map(|i| format!("<http://example.org/n{i}> <http://example.org/title> \"text {i}\" .\n"))
        .collect();
    h.s.load(&[crate::io::Source::from_bytes(
        nt.into_bytes(),
        crate::io::RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    assert!(h.pending().0);
    h.embed();
    assert_eq!(runs()[0], before[0] + 1);
    assert_eq!(Harness::dump(&h.s).len(), 50);
}
