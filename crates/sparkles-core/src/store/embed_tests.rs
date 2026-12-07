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
    /// Runs of query sources on this thread: `[full pass, bound to a subject, whole
    /// query for a batch]`.
    pub(super) static QUERY_RUNS: Cell<[u64; 3]> = const { Cell::new([0, 0, 0]) };
}

const EMB: &str = "http://example.org/emb";
const DIM: usize = 8;
const PREFIXES: &str = "PREFIX ex: <http://example.org/> ";

fn runs() -> [u64; 3] {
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
    tune: fn(&mut EmbeddingConfig),
    updates: Vec<String>,
}

impl Harness {
    fn new(query: &str) -> Harness {
        Harness::with(query, StoreOptions::default(), |_| {})
    }

    fn with(query: &str, opts: StoreOptions, tune: fn(&mut EmbeddingConfig)) -> Harness {
        let mock = MockProvider::start(DIM);
        let query = format!("{PREFIXES}{query}");
        let s = Harness::store(opts.clone());
        Harness::configure(&s, &mock, &query, tune);
        Harness {
            mock,
            s,
            query,
            opts,
            tune,
            updates: Vec::new(),
        }
    }

    fn store(opts: StoreOptions) -> Store {
        let s = Store::in_memory(opts);
        s.set_embedding_environment(Some(env()));
        s
    }

    fn configure(s: &Store, mock: &MockProvider, query: &str, tune: fn(&mut EmbeddingConfig)) {
        let mut c = VectorIndexConfig::new(EMB, DIM);
        let mut e = EmbeddingConfig::new(&mock.url(), "mock-model");
        e.max_retries = 0;
        e.query = Some(query.to_string());
        tune(&mut e);
        c.embedding = Some(e);
        s.create_vector_index("docs", c).unwrap();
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
            .queued()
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

    /// The vectors equal those of a new store that ran the same updates first and then
    /// embedded them with the one full pass of a new index, which never maintains an
    /// index incrementally; returns how many there are.
    fn parity(&self) -> usize {
        let saved = runs();
        let mock = MockProvider::start(DIM);
        let fresh = Harness::store(self.opts.clone());
        for u in &self.updates {
            crate::sparql::update::update(&fresh, u, &QueryOptions::default()).unwrap();
        }
        Harness::configure(&fresh, &mock, &self.query, self.tune);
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
    let h = Harness::with("SELECT ?s ?text WHERE { ?s ex:title ?text }", opts, |_| {});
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

#[test]
fn minus_keeps_the_rows_it_removes_out() {
    let mut h =
        Harness::new("SELECT ?s ?text WHERE { ?s ex:title ?text MINUS { ?s ex:blocked true } }");
    assert!(
        h.s.embed.works.lock()["docs"]
            .query_scope
            .as_ref()
            .unwrap()
            .local
            .is_none()
    );
    h.run("INSERT DATA { ex:b ex:title \"B\" }");
    h.embed();
    h.run("INSERT DATA { ex:a ex:title \"A\" ; ex:blocked true }");
    h.embed();
    assert_eq!(h.vectors("a"), 0);
    assert_eq!(h.vectors("b"), 1);
    h.run("INSERT DATA { ex:b ex:blocked true }");
    h.embed();
    assert_eq!(h.vectors("b"), 0);
    h.run("DELETE DATA { ex:a ex:blocked true }");
    h.embed();
    assert_eq!(h.vectors("a"), 1);
    assert_eq!(h.parity(), 1);
}

#[test]
fn graphs_and_terms_outside_the_patterns_keep_the_full_pass() {
    // the solutions depend on which named graphs exist
    let mut h = Harness::new(
        "SELECT ?s ?text ?g WHERE { GRAPH ?g { GRAPH ex:source { ?s ex:title ?text } } }",
    );
    assert!(h.s.embed.works.lock()["docs"].query_scope.is_none());
    h.run("INSERT DATA { GRAPH ex:source { ex:a ex:title \"A\" } }");
    h.embed();
    assert_eq!(h.parity(), 1);
    h.run("INSERT DATA { GRAPH ex:other { ex:z ex:unrelated 1 } }");
    h.embed();
    assert_eq!(h.parity(), 2);

    // the subject is a constant of the query, which a commit outside its patterns can
    // bring into the store
    let mut h = Harness::new("SELECT ?s ?text WHERE { VALUES (?s ?text) { (ex:doc \"text\") } }");
    assert!(h.s.embed.works.lock()["docs"].query_scope.is_none());
    h.embed();
    assert_eq!(h.vectors("doc"), 0);
    h.run("INSERT DATA { ex:doc ex:other \"x\" }");
    h.embed();
    assert_eq!(h.vectors("doc"), 1);
    h.parity();
}

#[test]
fn applied_waits_for_the_oldest_commit_of_a_pair() {
    let mut h = Harness::with(
        "SELECT ?s ?text WHERE { ?s ex:title ?text }",
        StoreOptions::default(),
        |e| e.batch_size = 2,
    );
    let data: String = (0..6)
        .map(|i| format!("ex:n{i} ex:title \"t{i}\" . "))
        .collect();
    h.run(&format!("INSERT DATA {{ {data} }}"));
    h.embed();
    // a pass for commit n, then a subject-local commit before it starts
    h.s.reembed("docs").unwrap();
    let n = h.s.snapshot().commit;
    h.run("INSERT DATA { ex:n0 ex:title \"more\" }");
    assert_eq!(h.pending(), (true, vec![pair("n0")]));
    let _attached = h.s.embed.attach();
    let mut steps = 0;
    loop {
        let st = h.s.embedding_status("docs").unwrap();
        if st.state == "idle" {
            break;
        }
        // every pair outstanding was dirtied by commit n
        assert!(st.applied_seq < n, "{} at step {steps}", st.applied_seq);
        match h.s.embed_prepare() {
            Prepared::Batch(b) => {
                let done = b.run(&|_| true);
                h.s.embed_apply(done);
            }
            Prepared::Progress => {}
            Prepared::Idle => break,
            Prepared::Wait(d) => std::thread::sleep(d),
        }
        steps += 1;
        assert!(steps < 100);
    }
    assert_eq!(
        h.s.embedding_status("docs").unwrap().applied_seq,
        h.s.snapshot().commit
    );
    // ex:n0 has two titles
    assert_eq!(h.parity(), 7);
}

#[test]
fn queued_pairs_stay_bounded_across_commits() {
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:title ?text }");
    h.embed();
    let first = h.s.snapshot().commit + 1;
    // the worker is away (paused or in backoff) while commits keep coming
    for c in 0..25 {
        let data: String = (0..100)
            .map(|i| format!("ex:c{c}n{i} ex:title \"t{c} {i}\" . "))
            .collect();
        h.run(&format!("INSERT DATA {{ {data} }}"));
        let (_, queued) = h.pending();
        assert!(queued.len() <= MAX_QUERY_PAIRS, "{}", queued.len());
    }
    let st = h.s.embedding_status("docs").unwrap();
    assert!(h.pending().0);
    assert!(st.applied_seq < first, "{}", st.applied_seq);
    h.embed();
    assert_eq!(h.parity(), 2500);
}

#[test]
fn a_rejection_ends_when_its_inputs_change() {
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:title ?text }");
    h.mock.state().reject = Some("BAD".into());
    h.run("INSERT DATA { ex:a ex:title \"BAD title\" . ex:b ex:title \"good\" }");
    h.embed();
    assert_eq!(h.vectors("a"), 0);
    assert_eq!(h.s.embedding_status("docs").unwrap().failed, 1);
    // the only title goes, the provider recovers, and the same title comes back
    h.run("DELETE DATA { ex:a ex:title \"BAD title\" }");
    h.embed();
    h.mock.state().reject = None;
    let before = runs();
    h.run("INSERT DATA { ex:a ex:title \"BAD title\" }");
    h.embed();
    assert_eq!(runs()[0], before[0], "no full run");
    assert_eq!(h.vectors("a"), 1);
    assert_eq!(h.parity(), 2);
}
