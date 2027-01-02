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

/// Step the worker until it hands out a batch.
fn next_batch(h: &Harness) -> Box<Batch> {
    for _ in 0..10_000 {
        match h.s.embed_prepare() {
            Prepared::Batch(b) => return b,
            Prepared::Progress => {}
            Prepared::Wait(d) => std::thread::sleep(d),
            Prepared::Idle => panic!("no batch"),
        }
    }
    panic!("no batch after many steps")
}

/// One step of the worker; `false` when it is idle.
fn step(h: &Harness) -> bool {
    match h.s.embed_prepare() {
        Prepared::Batch(b) => {
            let done = b.run(&|_| true);
            h.s.embed_apply(done);
        }
        Prepared::Progress => {}
        Prepared::Wait(d) => std::thread::sleep(d),
        Prepared::Idle => return false,
    }
    true
}

/// The running pass of the index: the commit of its snapshot and its position.
fn running(h: &Harness) -> Option<(u64, usize)> {
    let works = h.s.embed.works.lock();
    let p = works["docs"].pass.as_ref()?;
    p.running.as_ref().map(|r| (r.snap.commit, r.pos))
}

#[test]
fn a_pass_listed_before_a_promotion_is_followed_by_another() {
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:title ?text }");
    h.run("INSERT DATA { ex:a ex:title \"A\" }");
    h.embed();
    // a pass is asked for and lists its pairs from snapshot `snap`
    h.s.reembed("docs").unwrap();
    let (epoch, emb) = {
        let works = h.s.embed.works.lock();
        (works["docs"].epoch, works["docs"].emb.clone())
    };
    let snap = h.s.snapshot();
    let listed = list_pass(&snap, &emb, EMB);
    // meanwhile two commits, each within the limit, pass it together
    let first = snap.commit + 1;
    for c in 0..2 {
        let data: String = (0..600)
            .map(|i| format!("ex:c{c}n{i} ex:title \"t{c} {i}\" . "))
            .collect();
        h.run(&format!("INSERT DATA {{ {data} }}"));
    }
    {
        let works = h.s.embed.works.lock();
        let w = &works["docs"];
        assert_eq!(w.backlog(), 0);
        let p = w.pass.as_ref().unwrap();
        assert!(p.running.is_none());
        assert_eq!(p.upto, first + 1);
    }
    // the pass installs the list it read before those commits: a follow-up covers them
    h.s.embed_install_pass("docs", epoch, snap.clone(), listed);
    {
        let works = h.s.embed.works.lock();
        let w = &works["docs"];
        let p = w.pass.as_ref().unwrap();
        assert!(Arc::ptr_eq(&p.running.as_ref().unwrap().snap, &snap));
        let f = p.then.as_ref().expect("a follow-up pass");
        assert_eq!(f.upto, first + 1);
        // the follow-up keeps the gap those commits asked for, from this pass's start
        assert_eq!(f.gap, QUERY_PASS_GAP);
        assert_eq!(f.not_before, w.last_pass.unwrap() + QUERY_PASS_GAP);
    }
    assert!(h.s.embedding_status("docs").unwrap().applied_seq < first);
    let before = runs();
    h.embed();
    assert_eq!(
        runs()[0],
        before[0] + 1,
        "the follow-up pass listed its pairs"
    );
    assert_eq!(h.parity(), 1201);
}

#[test]
fn a_pass_takes_over_the_oldest_commit_of_the_pairs_it_covers() {
    let opts = StoreOptions {
        bulk_threshold: 10,
        ..Default::default()
    };
    let mut h = Harness::with("SELECT ?s ?text WHERE { ?s ex:title ?text }", opts, |e| {
        e.batch_size = 4
    });
    h.run("INSERT DATA { ex:a ex:title \"old\" }");
    h.embed();
    let vector_of_a = |h: &Harness| -> Vec<String> {
        Harness::dump(&h.s)
            .into_iter()
            .filter(|(_, s, _)| *s == ex("a"))
            .map(|(_, _, v)| v)
            .collect()
    };
    let stale = vector_of_a(&h);
    // commit A queues a change of ex:a's text
    h.run("DELETE DATA { ex:a ex:title \"old\" } ; INSERT DATA { ex:a ex:title \"new\" }");
    let a = h.s.snapshot().commit;
    assert_eq!(h.pending(), (false, vec![pair("a")]));
    // bulk commit B asks for a full pass, whose start covers A's pair
    let nt: String = (0..50)
        .map(|i| format!("<http://example.org/n{i}> <http://example.org/title> \"text {i}\" .\n"))
        .collect();
    h.s.load(&[crate::io::Source::from_bytes(
        nt.into_bytes(),
        crate::io::RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    assert!(h.s.snapshot().commit > a);
    assert!(h.pending().0);
    let _attached = h.s.embed.attach();
    let mut seen = Vec::new();
    for steps in 0.. {
        assert!(steps < 1000);
        let st = h.s.embedding_status("docs").unwrap();
        seen.push((st.applied_seq, vector_of_a(&h)));
        if st.state == "idle" || !step(&h) {
            break;
        }
    }
    let fresh = vector_of_a(&h);
    assert_eq!(fresh.len(), 1);
    assert_ne!(fresh, stale);
    // `appliedSeq` reaches A only once A's vector is reconciled
    for (applied, v) in seen {
        if applied >= a {
            assert_eq!(v, fresh, "applied {applied} with the vector of before {a}");
        }
    }
    assert_eq!(Harness::dump(&h.s).len(), 51);
}

#[test]
fn commits_during_a_large_pass_do_not_restart_it() {
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:title ?text }");
    h.embed();
    let data: String = (0..3000)
        .map(|i| format!("ex:n{i} ex:title \"t{i}\" . "))
        .collect();
    h.run(&format!("INSERT DATA {{ {data} }}"));
    assert!(h.pending().0);
    let before = runs();
    // the pass lists its pairs and queues those of its first step
    while running(&h).is_none_or(|(_, pos)| pos == 0) {
        assert!(step(&h));
    }
    let (snap, pos) = running(&h).unwrap();
    assert_eq!(pos, PASS_STEP);
    let backlog = |h: &Harness| {
        let works = h.s.embed.works.lock();
        (works["docs"].backlog(), works["docs"].commit_backlog())
    };
    assert_eq!(backlog(&h), (PASS_STEP, 0));
    // an ordinary commit of one subject queues its pair beside the pass's output
    h.run("INSERT DATA { ex:extra ex:title \"extra\" }");
    assert_eq!(backlog(&h), (PASS_STEP + 1, 1));
    assert_eq!(running(&h), Some((snap, PASS_STEP)));
    // the pass's output drains before it looks at more
    assert!(step(&h));
    assert_eq!(running(&h), Some((snap, PASS_STEP)));
    assert!(backlog(&h).0 < PASS_STEP + 1);
    // commits keep coming while it works, and it still ends
    let (mut commits, mut during) = (0, 0);
    for steps in 0.. {
        assert!(steps < 10_000);
        if steps % 2 == 0 && commits < 20 {
            during += usize::from(running(&h).is_some());
            h.run(&format!(
                "INSERT DATA {{ ex:more{commits} ex:title \"more\" }}"
            ));
            commits += 1;
        }
        if !step(&h) && commits == 20 {
            break;
        }
    }
    assert!(during > 0, "commits came while the pass ran");
    assert_eq!(runs()[0], before[0] + 1, "one listing, never restarted");
    let st = h.s.embedding_status("docs").unwrap();
    assert_eq!(st.applied_seq, h.s.snapshot().commit);
    assert_eq!(h.parity(), 3000 + 1 + 20);
}

#[test]
fn a_write_reads_inputs_again_only_after_a_commit_that_can_change_them() {
    let mut h = Harness::with(
        "SELECT ?s ?text WHERE { ?s ex:title ?text MINUS { ?s ex:blocked true } }",
        StoreOptions::default(),
        |e| e.batch_size = 1,
    );
    h.run("INSERT DATA { ex:a ex:title \"A\" . ex:b ex:title \"B\" . ex:c ex:title \"C\" }");
    h.embed();
    // a commit outside the footprint while the batch is out: the write trusts it
    h.run("INSERT DATA { ex:d ex:title \"D\" }");
    let b = next_batch(&h);
    let r = runs();
    h.run("INSERT DATA { ex:z ex:other 1 }");
    h.s.embed_apply(b.run(&|_| true));
    assert_eq!(runs(), r, "no run inside the write");
    assert_eq!(h.vectors("d"), 1);
    // one inside it: the write reads the batch's inputs again
    h.run("INSERT DATA { ex:y ex:title \"Y\" }");
    let b = next_batch(&h);
    let r = runs();
    h.run("INSERT DATA { ex:w ex:title \"W\" }");
    h.s.embed_apply(b.run(&|_| true));
    assert_eq!(runs()[2], r[2] + 1);
    assert_eq!(h.vectors("y"), 1);
    h.embed();
    assert_eq!(h.parity(), 6);
}

#[test]
fn passes_that_follow_each_other_let_their_output_drain() {
    // wide: every commit inside the footprint asks for a full pass
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:author ?a . ?a ex:name ?text }");
    h.run(
        "INSERT DATA { ex:a ex:author ex:p . ex:b ex:author ex:p . ex:c ex:author ex:q . \
         ex:p ex:name \"Herbert\" . ex:q ex:name \"Austen\" }",
    );
    let _attached = h.s.embed.attach();
    // a pass asked for may start at once, as one after a bulk load does
    let ready = |h: &Harness| {
        let mut works = h.s.embed.works.lock();
        if let Some(p) = works.get_mut("docs").unwrap().pass.as_mut() {
            p.not_before = Instant::now();
            if let Some(f) = p.then.as_mut() {
                f.not_before = Instant::now();
            }
        }
    };
    let (mut commits, mut steps) = (0, 0);
    while ["a", "b", "c"].iter().any(|s| h.vectors(s) == 0) {
        assert!(steps < 200, "no vector after {commits} commits");
        ready(&h);
        assert!(step(&h));
        // a commit inside the footprint while each pass runs from an older snapshot,
        // which changes no pair's text: another pass follows every one
        if running(&h).is_some_and(|(_, pos)| pos == 0) {
            h.run(&format!(
                "INSERT DATA {{ ex:x{commits} ex:name \"unused\" }}"
            ));
            commits += 1;
        }
        steps += 1;
    }
    assert!(commits > 0);
    h.embed();
    assert_eq!(h.parity(), 3);
}

#[test]
fn a_change_past_the_pair_limit_still_reports_its_inputs() {
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:title ?text }");
    h.run("INSERT DATA { ex:a ex:title \"A\" }");
    h.embed();
    let snap = h.s.snapshot();
    let works = h.s.embed.works.lock();
    let scope = works["docs"].query_scope.as_ref();
    let iri = |i: &str| snap.lookup_iri(i).unwrap();
    let (emb, title, a) = (
        iri(EMB),
        iri("http://example.org/title"),
        iri("http://example.org/a"),
    );
    // more vectors than the limit change first, then a text
    let mut log: Vec<(u8, [Id; 4])> = (0..=MAX_QUERY_PAIRS as u64)
        .map(|i| {
            (
                0,
                [Id((1 << 40) | i), emb, Id((1 << 41) | i), Id::DEFAULT_GRAPH],
            )
        })
        .collect();
    assert_eq!(
        query_change(&snap, scope, EMB, &log),
        (QueryChange::Full, false)
    );
    log.push((1, [a, title, a, Id::DEFAULT_GRAPH]));
    assert_eq!(
        query_change(&snap, scope, EMB, &log),
        (QueryChange::Full, true)
    );
}

#[test]
fn a_write_after_a_commit_past_the_pair_limit_reads_its_inputs_again() {
    let mut h = Harness::new("SELECT ?s ?text WHERE { ?s ex:title ?text }");
    // the subjects whose vectors go are interned before ex:zz, so that their quads come
    // first in the commit's log
    let data: String = (0..=MAX_QUERY_PAIRS)
        .map(|i| format!("ex:v{i} ex:title \"t{i}\" . "))
        .collect();
    h.run(&format!("INSERT DATA {{ {data} }}"));
    h.embed();
    h.run("INSERT DATA { ex:zz ex:title \"A1\" }");
    h.embed();
    let vector_of_zz = |h: &Harness| -> Vec<String> {
        Harness::dump(&h.s)
            .into_iter()
            .filter(|(_, s, _)| *s == ex("zz"))
            .map(|(_, _, v)| v)
            .collect()
    };
    let first = vector_of_zz(&h);
    assert_eq!(first.len(), 1);
    // a batch for ex:zz's text A2 goes out
    h.run("DELETE DATA { ex:zz ex:title \"A1\" } ; INSERT DATA { ex:zz ex:title \"A2\" }");
    let b = next_batch(&h);
    // one commit drops more vectors than the limit and changes ex:zz's text again
    h.run(&format!(
        "DELETE {{ ?s <{EMB}> ?v }} WHERE {{ ?s <{EMB}> ?v ; ex:title ?t FILTER(STRSTARTS(?t, \"t\")) }} ; \
         DELETE DATA {{ ex:zz ex:title \"A2\" }} ; INSERT DATA {{ ex:zz ex:title \"A3\" }}"
    ));
    assert!(h.pending().0);
    // the write reads ex:zz's inputs again and leaves its vector alone
    h.s.embed_apply(b.run(&|_| true));
    assert_eq!(vector_of_zz(&h), first, "the vector of an obsolete text");
    h.embed();
    assert_ne!(vector_of_zz(&h), first);
    assert_eq!(h.parity(), MAX_QUERY_PAIRS + 2);
}

/// A branch uses the environment of its dataset, whether it was open when that was set or
/// not, unless it has one of its own.
#[test]
fn a_branch_uses_the_environment_of_its_dataset() {
    let named = |name: &str| Environment {
        secrets: [(
            name.into(),
            crate::vector::embed::SecretSource::Env(name.into()),
        )]
        .into(),
        ..Default::default()
    };
    let secret = |s: &Store| s.embedder().env().secrets.keys().next().cloned();
    let dir = tempfile::tempdir().unwrap();
    for main in [
        Store::in_memory(StoreOptions::default()),
        Store::open(dir.path(), StoreOptions::default()).unwrap(),
    ] {
        let branch = |name: &str| {
            main.create_branch(name, &Default::default()).unwrap();
            main.branch(name).unwrap()
        };
        let early = branch("early");
        main.set_embedding_environment(Some(named("dataset")));
        let late = branch("late");
        for s in [&early, &late] {
            assert_eq!(secret(s).as_deref(), Some("dataset"));
        }
        late.set_embedding_environment(Some(named("branch")));
        assert_eq!(secret(&late).as_deref(), Some("branch"));
        assert_eq!(secret(&main).as_deref(), Some("dataset"));
        late.set_embedding_environment(None);
        main.set_embedding_environment(None);
        for s in [&main, &early, &late] {
            assert_eq!(secret(s), None);
        }
    }
}
