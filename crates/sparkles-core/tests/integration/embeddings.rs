//! Embeddings computed on write (F08) against a mock OpenAI-compatible endpoint:
//! reconciliation of inserts, changes and deletions, filters, graphs, outages,
//! restarts, re-embedding, rejected inputs, text queries, secrets and the outbound
//! policy.

use sparkles_core::commit::CommitKind;
use sparkles_core::outbound::OutboundPolicy;
use sparkles_core::sparql::update::update;
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::vector::VectorIndexConfig;
use sparkles_core::vector::embed::mock::MockProvider;
use sparkles_core::vector::embed::{
    ApiKey, ChunkUnit, Chunking, EmbeddingConfig, Environment, FailureKind, Prepared, SecretSource,
};
use std::time::Duration;

const EMB: &str = "http://example.org/emb";
const LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const DIM: usize = 8;
const PREFIXES: &str = "PREFIX ex: <http://example.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> PREFIX spk: <urn:x-sparkles:> ";

/// Loopback endpoints are allowed: the mock listens there.
fn env() -> Environment {
    Environment {
        outbound: OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn config(mock: &MockProvider, f: impl FnOnce(&mut EmbeddingConfig)) -> VectorIndexConfig {
    let mut c = VectorIndexConfig::new(EMB, DIM);
    let mut e = EmbeddingConfig::new(&mock.url(), "mock-model").from_predicates(&[LABEL]);
    e.max_retries = 0;
    f(&mut e);
    c.embedding = Some(e);
    c
}

fn store(mock: &MockProvider, f: impl FnOnce(&mut EmbeddingConfig)) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.set_embedding_environment(Some(env()));
    s.create_vector_index("docs", config(mock, f)).unwrap();
    s
}

fn run(s: &Store, q: &str) {
    update(s, &format!("{PREFIXES}{q}"), &QueryOptions::default()).unwrap();
}

fn embed(s: &Store) {
    s.embed_until_idle(Duration::from_secs(20)).unwrap();
}

/// The vectors of `subject` (in `graph`, else the default graph), sorted.
fn vectors(s: &Store, subject: &str, graph: Option<&str>) -> Vec<String> {
    let pattern = format!("<{subject}> <{EMB}> ?v");
    let q = match graph {
        Some(g) => format!("SELECT ?v WHERE {{ GRAPH <{g}> {{ {pattern} }} }}"),
        None => format!("SELECT ?v WHERE {{ {pattern} }}"),
    };
    let r = query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
    let mut out: Vec<String> = r
        .rows()
        .unwrap()
        .into_iter()
        .filter_map(|row| match &row.values()[0] {
            Some(oxrdf::Term::Literal(l)) => Some(l.value().to_string()),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// The literal the worker writes for `text`.
fn expected(text: &str) -> String {
    sparkles_core::vector::canonical(&MockProvider::vector(DIM, text))
}

#[test]
fn inserts_changes_and_deletes_are_reconciled() {
    let mock = MockProvider::start(DIM);
    let s = store(&mock, |_| {});
    run(
        &s,
        "INSERT DATA { ex:a rdfs:label \"alpha\" . ex:b rdfs:label \"beta\" . ex:c ex:other \"x\" }",
    );
    let head = s.snapshot().commit;
    let st = s.embedding_status("docs").unwrap();
    assert_eq!((st.state.as_str(), st.backlog), ("paused", 2));
    assert!(st.applied_seq < head);
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/a", None),
        [expected("alpha")]
    );
    assert_eq!(
        vectors(&s, "http://example.org/b", None),
        [expected("beta")]
    );
    assert!(vectors(&s, "http://example.org/c", None).is_empty());
    let st = s.embedding_status("docs").unwrap();
    assert_eq!((st.state.as_str(), st.backlog, st.embedded), ("idle", 0, 2));
    assert_eq!(st.applied_seq, s.snapshot().commit);
    // the vectors came in one commit of their own kind
    let last = s.commit(s.snapshot().commit).unwrap();
    assert_eq!(last.kind, CommitKind::Embed);

    // a changed label replaces its vector; a second label adds one
    run(
        &s,
        "DELETE DATA { ex:a rdfs:label \"alpha\" } ; INSERT DATA { ex:a rdfs:label \"alpha2\" . ex:b rdfs:label \"bravo\" }",
    );
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/a", None),
        [expected("alpha2")]
    );
    let mut b = vec![expected("beta"), expected("bravo")];
    b.sort();
    assert_eq!(vectors(&s, "http://example.org/b", None), b);

    // deleting the text deletes the vectors
    run(&s, "DELETE WHERE { ex:b rdfs:label ?l }");
    embed(&s);
    assert!(vectors(&s, "http://example.org/b", None).is_empty());

    // nothing changed: no request
    let before = mock.state().requests;
    run(&s, "INSERT DATA { ex:a ex:other \"unrelated\" }");
    embed(&s);
    assert_eq!(mock.state().requests, before);
}

#[test]
fn languages_classes_graphs_and_combined_inputs() {
    let mock = MockProvider::start(DIM);
    let s = store(&mock, |e| {
        e.languages = Some(vec!["en".into(), "".into()]);
        e.classes = vec!["http://example.org/Doc".into()];
        e.input_prefix = "passage: ".into();
    });
    run(
        &s,
        r#"INSERT DATA {
        ex:a a ex:Doc ; rdfs:label "cat"@en , "chat"@fr , "plain" .
        ex:b rdfs:label "untyped"@en .
        GRAPH ex:g { ex:c a ex:Doc ; rdfs:label "in a graph" }
    }"#,
    );
    embed(&s);
    let mut a = vec![expected("passage: cat"), expected("passage: plain")];
    a.sort();
    assert_eq!(vectors(&s, "http://example.org/a", None), a);
    assert!(vectors(&s, "http://example.org/b", None).is_empty());
    assert_eq!(
        vectors(&s, "http://example.org/c", Some("http://example.org/g")),
        [expected("passage: in a graph")]
    );
    // the type arrives, then goes
    run(&s, "INSERT DATA { ex:b a ex:Doc }");
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/b", None),
        [expected("passage: untyped")]
    );
    run(&s, "DELETE DATA { ex:b a ex:Doc }");
    embed(&s);
    assert!(vectors(&s, "http://example.org/b", None).is_empty());

    let mock2 = MockProvider::start(DIM);
    let s = store(&mock2, |e| {
        e.combine = true;
        e.predicates.push("http://example.org/body".into());
    });
    run(
        &s,
        "INSERT DATA { ex:d rdfs:label \"Title\" ; ex:body \"Body text\" }",
    );
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/d", None),
        [expected("Title\nBody text")]
    );
}

#[test]
fn query_sources() {
    let mock = MockProvider::start(DIM);
    let s = store(&mock, |e| {
        e.predicates.clear();
        e.query = Some(
            "PREFIX ex: <http://example.org/> SELECT ?s ?text WHERE { ?s ex:title ?t ; ex:year ?y BIND(CONCAT(?t, \" (\", STR(?y), \")\") AS ?text) }".into(),
        );
    });
    run(
        &s,
        "INSERT DATA { ex:a ex:title \"Dune\" ; ex:year 1965 . ex:b ex:title \"no year\" }",
    );
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/a", None),
        [expected("Dune (1965)")]
    );
    assert!(vectors(&s, "http://example.org/b", None).is_empty());
    run(&s, "INSERT DATA { ex:b ex:year 2000 }");
    // passes of query sources are spaced by a second
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/b", None),
        [expected("no year (2000)")]
    );
}

#[test]
fn outages_back_off_and_writes_go_on() {
    let mock = MockProvider::start(DIM);
    let s = store(&mock, |_| {});
    mock.state().fail = Some(503);
    run(&s, "INSERT DATA { ex:a rdfs:label \"alpha\" }");
    assert!(s.embed_until_idle(Duration::from_secs(2)).is_err());
    let st = s.embedding_status("docs").unwrap();
    assert_eq!(st.state, "backoff");
    assert_eq!(st.backlog, 1);
    assert!(st.retry_at.is_some());
    let e = st.last_error.unwrap();
    assert_eq!(e.code, "transient");
    assert!(e.message.contains("503"), "{}", e.message);
    // the provider's own words are in the log only
    assert!(!e.message.contains("the mock is failing"), "{}", e.message);
    // writes are not held up
    run(&s, "INSERT DATA { ex:b rdfs:label \"beta\" }");
    assert_eq!(s.embedding_status("docs").unwrap().backlog, 2);
    // the metrics count the failed batch by kind, and the commits not yet embedded
    let m = &s.embedding_metrics()[0];
    assert_eq!(m.index, "docs");
    assert_eq!(m.failures[FailureKind::Transient as usize], 1, "{m:?}");
    assert_eq!(m.failures.iter().sum::<u64>(), 1, "{m:?}");
    assert_eq!((m.vectors, m.backlog, m.lag), (0, 2, 2), "{m:?}");
    mock.state().fail = None;
    s.retry_embedding();
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/a", None),
        [expected("alpha")]
    );
    assert_eq!(
        vectors(&s, "http://example.org/b", None),
        [expected("beta")]
    );
    assert_eq!(s.embedding_status("docs").unwrap().state, "idle");
    let m = &s.embedding_metrics()[0];
    assert_eq!((m.vectors, m.backlog, m.lag), (2, 0, 0), "{m:?}");
    assert_eq!(m.inputs, 3, "{m:?}");
    assert_eq!(m.requests, mock.state().requests, "{m:?}");
}

#[test]
fn rejected_inputs_fail_alone() {
    let mock = MockProvider::start(DIM);
    let s = store(&mock, |_| {});
    mock.state().reject = Some("BAD".into());
    run(
        &s,
        "INSERT DATA { ex:a rdfs:label \"good one\" . ex:b rdfs:label \"BAD input\" . ex:c rdfs:label \"good two\" . ex:d rdfs:label \"good three\" }",
    );
    embed(&s);
    for x in ["a", "c", "d"] {
        assert_eq!(
            vectors(&s, &format!("http://example.org/{x}"), None).len(),
            1,
            "{x}"
        );
    }
    assert!(vectors(&s, "http://example.org/b", None).is_empty());
    let st = s.embedding_status("docs").unwrap();
    assert_eq!(st.failed, 1);
    let m = &s.embedding_metrics()[0];
    assert_eq!(m.failures[FailureKind::Rejected as usize], 1, "{m:?}");
    assert_eq!(m.failures.iter().sum::<u64>(), 1, "{m:?}");
    assert_eq!(m.vectors, 3, "{m:?}");
    let e = st.last_error.unwrap();
    assert_eq!(e.subject.as_deref(), Some("<http://example.org/b>"));
    assert_eq!(e.code, "rejected");
    assert!(e.message.contains("400"), "{}", e.message);
    assert!(!e.message.contains("input rejected"), "{}", e.message);
    // not tried again until its text changes
    let before = mock.state().requests;
    embed(&s);
    assert_eq!(mock.state().requests, before);
    run(
        &s,
        "DELETE DATA { ex:b rdfs:label \"BAD input\" } ; INSERT DATA { ex:b rdfs:label \"fixed\" }",
    );
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/b", None),
        [expected("fixed")]
    );
}

#[test]
fn restarts_catch_up_without_embedding_again() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockProvider::start(DIM);
    {
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        s.set_embedding_environment(Some(env()));
        s.create_vector_index("docs", config(&mock, |_| {}))
            .unwrap();
        run(
            &s,
            "INSERT DATA { ex:a rdfs:label \"alpha\" . ex:b rdfs:label \"beta\" }",
        );
        embed(&s);
    }
    assert_eq!(mock.state().inputs.len(), 2);
    {
        // written while no worker ran
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        run(
            &s,
            "INSERT DATA { ex:c rdfs:label \"gamma\" } ; DELETE DATA { ex:b rdfs:label \"beta\" }",
        );
    }
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    s.set_embedding_environment(Some(env()));
    embed(&s);
    // only the new text was sent; the deleted one lost its vector
    assert_eq!(mock.state().inputs, ["alpha", "beta", "gamma"]);
    assert_eq!(
        vectors(&s, "http://example.org/c", None),
        [expected("gamma")]
    );
    assert!(vectors(&s, "http://example.org/b", None).is_empty());

    // re-embedding sends every text again
    s.reembed("docs").unwrap();
    embed(&s);
    let mut sent = mock.state().inputs[3..].to_vec();
    sent.sort();
    assert_eq!(sent, ["alpha", "gamma"]);

    // a new model embeds everything again, a new URL does not
    let mut c = s.vector_configs()["docs"].clone();
    c.embedding.as_mut().unwrap().model = "other-model".into();
    s.create_vector_index("docs", c.clone()).unwrap();
    embed(&s);
    assert_eq!(mock.state().inputs.len(), 7);
    let other = MockProvider::start(DIM);
    c.embedding.as_mut().unwrap().url = other.url();
    s.create_vector_index("docs", c).unwrap();
    embed(&s);
    assert_eq!(other.state().inputs.len(), 0);
}

#[test]
fn bulk_loads_are_embedded() {
    let mock = MockProvider::start(DIM);
    let s = Store::in_memory(StoreOptions {
        bulk_threshold: 10,
        ..Default::default()
    });
    s.set_embedding_environment(Some(env()));
    s.create_vector_index("docs", config(&mock, |_| {}))
        .unwrap();
    let nt: String = (0..50)
        .map(|i| format!("<http://example.org/n{i}> <{LABEL}> \"text {i}\" .\n"))
        .collect();
    s.load(&[sparkles_core::io::Source::from_bytes(
        nt.into_bytes(),
        sparkles_core::io::RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/n7", None),
        [expected("text 7")]
    );
    assert_eq!(s.embedding_status("docs").unwrap().embedded, 50);
}

#[test]
fn searches_with_text() {
    let mock = MockProvider::start(DIM);
    let s = store(&mock, |e| e.query_prefix = String::new());
    run(
        &s,
        "INSERT DATA { ex:a rdfs:label \"alpha\" . ex:b rdfs:label \"beta\" . ex:c rdfs:label \"gamma\" }",
    );
    embed(&s);
    let q = format!(
        "{PREFIXES}SELECT ?s ?score WHERE {{ (?s ?score) spk:vectorSearch (ex:emb \"beta\" 1) }}"
    );
    let r = query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
    let rows = r.rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows.row(0).unwrap().values()[0]
            .as_ref()
            .unwrap()
            .to_string(),
        "<http://example.org/b>"
    );
    // a variable bound to text, and a cached second query
    let requests = mock.state().requests;
    let q = format!(
        "{PREFIXES}SELECT ?s WHERE {{ VALUES ?q {{ \"beta\" }} (?s ?score) spk:vectorSearch (ex:emb ?q 1) }}"
    );
    let r = query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
    assert_eq!(
        r.row(0).unwrap().values()[0].as_ref().unwrap().to_string(),
        "<http://example.org/b>"
    );
    assert_eq!(mock.state().requests, requests);
    // an index without a provider
    let q = format!(
        "{PREFIXES}SELECT ?s WHERE {{ (?s ?score) spk:vectorSearch (ex:nope \"beta\" 1) }}"
    );
    let Err(e) = query(s.snapshot(), &q, &QueryOptions::default()) else {
        panic!("no error")
    };
    assert!(e.to_string().contains("no embedding provider"), "{e}");
    // the provider fails: 502-style service error
    mock.state().fail = Some(500);
    let q = format!(
        "{PREFIXES}SELECT ?s WHERE {{ (?s ?score) spk:vectorSearch (ex:emb \"something new\" 1) }}"
    );
    let Err(e) = query(s.snapshot(), &q, &QueryOptions::default()) else {
        panic!("no error")
    };
    assert!(matches!(e, sparkles_core::Error::Service(_)), "{e:?}");
    assert!(!e.to_string().contains("the mock is failing"), "{e}");
}

#[test]
fn long_texts_are_embedded_in_chunks() {
    let mock = MockProvider::start(DIM);
    let chunking = Chunking {
        size: 24,
        overlap: 8,
        unit: ChunkUnit::Chars,
    };
    let s = store(&mock, |e| {
        e.chunking = Some(chunking);
        e.input_prefix = "passage: ".into();
    });
    let long = "the quick brown fox jumps over the lazy dog and runs into the woods";
    run(
        &s,
        &format!("INSERT DATA {{ ex:a rdfs:label \"{long}\" . ex:b rdfs:label \"short\" }}"),
    );
    embed(&s);
    // one vector per chunk, each chunk with the prefix
    let chunks = chunking.split(long);
    assert!(chunks.len() > 2, "{chunks:?}");
    let mut want: Vec<String> = chunks
        .iter()
        .map(|c| expected(&format!("passage: {c}")))
        .collect();
    want.sort();
    want.dedup();
    assert_eq!(vectors(&s, "http://example.org/a", None), want);
    // a text that fits is one input, as without chunking
    assert_eq!(
        vectors(&s, "http://example.org/b", None),
        [expected("passage: short")]
    );
    // a search finds the subject by its nearest chunk
    let last = format!("passage: {}", chunks.last().unwrap());
    let q = format!(
        "{PREFIXES}SELECT ?s WHERE {{ (?s ?score) spk:vectorSearch (ex:emb \"{last}\" 1) }}"
    );
    let r = query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
    assert_eq!(
        r.row(0).unwrap().values()[0].as_ref().unwrap().to_string(),
        "<http://example.org/a>"
    );
    // changing the chunking embeds the texts again
    let before = mock.state().requests;
    s.create_vector_index(
        "docs",
        config(&mock, |e| e.input_prefix = "passage: ".into()),
    )
    .unwrap();
    embed(&s);
    assert!(mock.state().requests > before);
    assert_eq!(
        vectors(&s, "http://example.org/a", None),
        [expected(&format!("passage: {long}"))]
    );
}

#[test]
fn tokens_per_minute_spaces_the_batches() {
    let mock = MockProvider::start(DIM);
    let s = store(&mock, |e| {
        e.batch_size = 1;
        // 40 characters are about 10 tokens, a tenth of the minute's budget
        e.tokens_per_minute = 100;
    });
    let text = "x".repeat(40);
    run(
        &s,
        &format!("INSERT DATA {{ ex:a rdfs:label \"{text}\" . ex:b rdfs:label \"{text}y\" }}"),
    );
    // the worker's steps by hand: a full pass, then the first batch
    let batch = loop {
        match s.embed_prepare() {
            Prepared::Batch(b) => break b,
            Prepared::Progress => continue,
            Prepared::Idle => panic!("idle with a backlog"),
            Prepared::Wait(d) => panic!("waits {d:?} before the first batch"),
        }
    };
    s.embed_apply(batch.run(&|_| true));
    // the next batch waits about six seconds (10 tokens of 100 a minute)
    match s.embed_prepare() {
        Prepared::Wait(d) => assert!(
            d > Duration::from_secs(4) && d <= Duration::from_secs(7),
            "{d:?}"
        ),
        _ => panic!("no wait for the token budget"),
    }
    assert_eq!(mock.state().requests, 1);
}

#[test]
fn secrets_and_the_outbound_policy() {
    let mock = MockProvider::start(DIM);
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key");
    std::fs::write(&key, "sk-test\n").unwrap();
    let s = store(&mock, |e| {
        e.api_key = Some(ApiKey::Secret("mock".into()));
        e.send_dimensions = true;
    });
    let mut e = env();
    e.secrets
        .insert("mock".into(), SecretSource::File(key.clone()));
    s.set_embedding_environment(Some(e));
    run(&s, "INSERT DATA { ex:a rdfs:label \"alpha\" }");
    embed(&s);
    assert_eq!(
        mock.state().auth.last().unwrap().as_deref(),
        Some("Bearer sk-test")
    );
    assert_eq!(
        mock.state().models.last().unwrap(),
        &("mock-model".to_string(), Some(DIM as u64))
    );

    // an unknown secret fails the requests and shows in the status
    s.set_embedding_environment(Some(env()));
    run(&s, "INSERT DATA { ex:b rdfs:label \"beta\" }");
    assert!(s.embed_until_idle(Duration::from_secs(1)).is_err());
    let err = s
        .embedding_status("docs")
        .unwrap()
        .last_error
        .unwrap()
        .message;
    assert!(err.contains("no embedding secret named \"mock\""), "{err}");

    // a secret whose file cannot be read is named, and its file is not
    let mut e = env();
    e.secrets.insert(
        "mock".into(),
        SecretSource::File(dir.path().join("marker-secret")),
    );
    s.set_embedding_environment(Some(e));
    s.retry_embedding();
    assert!(s.embed_until_idle(Duration::from_secs(1)).is_err());
    let e = s.embedding_status("docs").unwrap().last_error.unwrap();
    assert_eq!(e.code, "fatal");
    assert!(
        e.message
            .contains("the embedding secret \"mock\" cannot be read"),
        "{}",
        e.message
    );
    for private in ["marker-secret", "os error", dir.path().to_str().unwrap()] {
        assert!(!e.message.contains(private), "{}", e.message);
    }

    // the default policy refuses loopback: nothing is sent
    let refused = MockProvider::start(DIM);
    let s = Store::in_memory(StoreOptions::default());
    s.set_embedding_environment(Some(Environment::default()));
    s.create_vector_index("docs", config(&refused, |_| {}))
        .unwrap();
    run(&s, "INSERT DATA { ex:a rdfs:label \"alpha\" }");
    assert!(s.embed_until_idle(Duration::from_secs(1)).is_err());
    assert_eq!(refused.state().requests, 0);
    let err = s
        .embedding_status("docs")
        .unwrap()
        .last_error
        .unwrap()
        .message;
    assert!(err.contains("refused") || err.contains("loopback"), "{err}");

    // disabled: no work, no text queries
    s.set_embedding_environment(Some(Environment {
        enabled: false,
        ..env()
    }));
    assert_eq!(s.embedding_status("docs").unwrap().state, "disabled");
}

#[test]
fn configuration_errors() {
    let mock = MockProvider::start(DIM);
    let s = Store::in_memory(StoreOptions::default());
    let mut c = config(&mock, |_| {});
    c.embedding.as_mut().unwrap().predicates = vec![EMB.into()];
    assert!(
        s.create_vector_index("x", c)
            .unwrap_err()
            .to_string()
            .contains("cannot be a source")
    );
    assert!(s.reembed("x").is_err());
    // credentials belong in apiKey
    let mut c = config(&mock, |_| {});
    c.embedding.as_mut().unwrap().url = "http://user:secret@127.0.0.1:1/v1/embeddings".into();
    assert!(
        s.create_vector_index("y", c)
            .unwrap_err()
            .to_string()
            .contains("credentials go in apiKey")
    );
}

#[test]
fn text_that_changes_while_its_request_is_out_is_embedded_again() {
    use sparkles_core::vector::embed::Prepared;
    let mock = MockProvider::start(DIM);
    let s = store(&mock, |_| {});
    run(&s, "INSERT DATA { ex:a rdfs:label \"first\" }");
    let batch = loop {
        match s.embed_prepare() {
            Prepared::Batch(b) => break b,
            Prepared::Progress => continue,
            _ => panic!("no batch"),
        }
    };
    let done = batch.run(&|_| true);
    run(
        &s,
        "DELETE DATA { ex:a rdfs:label \"first\" } ; INSERT DATA { ex:a rdfs:label \"second\" }",
    );
    s.embed_apply(done);
    // the stale vector was not written, and the new text waits
    assert!(vectors(&s, "http://example.org/a", None).is_empty());
    assert_eq!(s.embedding_status("docs").unwrap().backlog, 1);
    embed(&s);
    assert_eq!(
        vectors(&s, "http://example.org/a", None),
        [expected("second")]
    );
}

/// Providers of a test: `remote` sends to the mock with a key, `local` answers in the
/// process with the mock's vectors, reversed for queries (spec F12 §6).
#[derive(Debug)]
struct TestProviders {
    url: String,
}

struct Local;

impl sparkles_core::vector::embed::LocalModel for Local {
    fn embed(
        &self,
        inputs: &[String],
        query: bool,
        dimension: Option<usize>,
    ) -> Result<Vec<Vec<f32>>, sparkles_core::vector::embed::client::CallError> {
        assert_eq!(dimension, None);
        Ok(inputs
            .iter()
            .map(|t| {
                let mut v = MockProvider::vector(DIM, t);
                if query {
                    v.reverse();
                }
                v
            })
            .collect())
    }
}

impl sparkles_core::vector::embed::Providers for TestProviders {
    fn resolve(
        &self,
        provider: &str,
        model: &str,
    ) -> Result<sparkles_core::vector::embed::Target, sparkles_core::vector::embed::client::CallError>
    {
        use sparkles_core::vector::embed::Target;
        assert_eq!(model, "m");
        match provider {
            "remote" => Ok(Target::Remote {
                url: self.url.clone(),
                bearer: Some("k-1".into()),
            }),
            "local" => Ok(Target::Local(std::sync::Arc::new(Local))),
            p => Err(sparkles_core::vector::embed::client::CallError::Fatal(
                format!("no provider {p}"),
            )),
        }
    }
}

fn provider_store(env: Environment, provider: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.set_embedding_environment(Some(env));
    let mut c = VectorIndexConfig::new(EMB, DIM);
    let mut e = EmbeddingConfig::new("", "m").from_predicates(&[LABEL]);
    e.provider = Some(provider.into());
    e.max_retries = 0;
    c.embedding = Some(e);
    s.create_vector_index("docs", c).unwrap();
    s
}

#[test]
fn providers_of_the_model_configuration() {
    let mock = MockProvider::start(DIM);
    let providers = std::sync::Arc::new(TestProviders { url: mock.url() });
    for name in ["remote", "local"] {
        let s = provider_store(
            Environment {
                providers: Some(providers.clone()),
                ..env()
            },
            name,
        );
        let before = mock.state().requests;
        run(&s, "INSERT DATA { ex:a rdfs:label \"alpha\" }");
        embed(&s);
        assert_eq!(
            vectors(&s, "http://example.org/a", None),
            [expected("alpha")]
        );
        let st = s.embedding_status("docs").unwrap();
        assert_eq!(st.endpoint, format!("provider:{name}"));
        if name == "remote" {
            assert!(mock.state().requests > before);
            assert_eq!(
                mock.state().auth.last().unwrap().as_deref(),
                Some("Bearer k-1")
            );
        } else {
            assert_eq!(mock.state().requests, before);
            // a query is embedded as a query: the local model reverses its vector, so
            // the stored text's vector is not taken from the cache
            let q = format!(
                "{PREFIXES}SELECT ?s ?score WHERE {{ (?s ?score) spk:vectorSearch (ex:emb \"alpha\" 1) }}"
            );
            let r = query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
            let score: f64 = match &r.row(0).unwrap().values()[1] {
                Some(oxrdf::Term::Literal(l)) => l.value().parse().unwrap(),
                t => panic!("{t:?}"),
            };
            assert!(score < 0.9999, "{score}");
        }
    }
    // a provider and a URL at once, or a key with a provider, are refused
    let mut e = EmbeddingConfig::new("http://x/", "m").from_predicates(&[LABEL]);
    e.provider = Some("remote".into());
    assert!(e.validate(EMB).is_err());
    e.url.clear();
    e.validate(EMB).unwrap();
    e.api_key = Some(ApiKey::Secret("k".into()));
    assert!(e.validate(EMB).is_err());
    // without providers in the environment the batch fails with the reason
    let s = provider_store(env(), "remote");
    run(&s, "INSERT DATA { ex:a rdfs:label \"alpha\" }");
    let _ = s.embed_until_idle(Duration::from_secs(2));
    let st = s.embedding_status("docs").unwrap();
    let m = st.last_error.unwrap().message;
    assert!(m.contains("no model configuration"), "{m}");
}
