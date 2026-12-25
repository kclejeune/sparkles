//! Integration tests for R2-P2: automatic federated bound joins (`SERVICE` runtime
//! key pushdown / single-chunk `VALUES`).

use oxrdf::{BaseDirection, Literal, NamedNode, Term};
use sparkles_core::id::Id;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::outbound::{Allow, OutboundPolicy};
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::sparql::results::{SolutionsFormat, write_solutions};
use sparkles_core::sparql::{
    CursorOptions, FallbackPolicy, LocalEndpoints, LocalTarget, Optimizations, QueryOptions,
    explain, query, select_cursor,
};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::{BudgetKind, Error};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn store_from_nt(nt: &str) -> Arc<Store> {
    let s = Store::in_memory(StoreOptions::default());
    if !nt.is_empty() {
        s.load(&[Source::from_bytes(
            nt.as_bytes().to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    }
    Arc::new(s)
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    query: String,
    rows_returned: usize,
}

/// In-process mock SPARQL HTTP endpoint backed by a `Store`, recording every received
/// query and the exact number of rows returned per request.
struct MockServiceHandler {
    port: u16,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    /// `0` = never fail; `usize::MAX` = always fail; `n > 0` = fail on the n-th request (1-based).
    fail_on_request: Arc<AtomicUsize>,
    request_counter: Arc<AtomicUsize>,
    /// When true, emit a SPARQL JSON response whose `results` precede `head` (late-head).
    late_head_json: Arc<AtomicBool>,
}

impl MockServiceHandler {
    fn start(data: Arc<Store>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let fail_on_request = Arc::new(AtomicUsize::new(0));
        let request_counter = Arc::new(AtomicUsize::new(0));
        let late_head_json = Arc::new(AtomicBool::new(false));

        let (req_log, fail_at, counter, late_head) = (
            requests.clone(),
            fail_on_request.clone(),
            request_counter.clone(),
            late_head_json.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (data, req_log, fail_at, counter, late_head) = (
                    data.clone(),
                    req_log.clone(),
                    fail_at.clone(),
                    counter.clone(),
                    late_head.clone(),
                );
                std::thread::spawn(move || {
                    handle_http(stream, &data, &req_log, &fail_at, &counter, &late_head);
                });
            }
        });

        Self {
            port,
            requests,
            fail_on_request,
            request_counter,
            late_head_json,
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/sparql", self.port)
    }

    fn reset(&self) -> Vec<RecordedRequest> {
        self.request_counter.store(0, Ordering::SeqCst);
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    fn set_fail_always(&self, yes: bool) {
        self.fail_on_request
            .store(if yes { usize::MAX } else { 0 }, Ordering::SeqCst);
    }

    fn set_late_head_json(&self, yes: bool) {
        self.late_head_json.store(yes, Ordering::SeqCst);
    }
}

fn handle_http(
    mut stream: TcpStream,
    data: &Store,
    requests: &Mutex<Vec<RecordedRequest>>,
    fail_on_request: &AtomicUsize,
    request_counter: &AtomicUsize,
    late_head_json: &AtomicBool,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(k) => buf.extend_from_slice(&chunk[..k]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let content_len: usize = head
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())?
        })
        .unwrap_or(0);
    while buf.len() < head_end + content_len {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(k) => buf.extend_from_slice(&chunk[..k]),
        }
    }
    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
    let form = reqwest::Url::parse(&format!("http://x/?{body}")).unwrap();
    let q = form
        .query_pairs()
        .find(|(k, _)| k == "query")
        .map(|(_, v)| v.to_string())
        .unwrap_or_default();

    let req_num = request_counter.fetch_add(1, Ordering::SeqCst) + 1;
    let fail_mode = fail_on_request.load(Ordering::SeqCst);
    let should_fail = fail_mode == usize::MAX || (fail_mode > 0 && req_num == fail_mode);

    let (status, resp_body, rows_returned) = if should_fail {
        (
            "500 Internal Server Error",
            b"mock endpoint failure".to_vec(),
            0,
        )
    } else if late_head_json.load(Ordering::SeqCst) {
        let late = br#"{"results":{"bindings":[{"s":{"type":"uri","value":"urn:item/7"},"label":{"type":"literal","value":"Item 7"}}]},"head":{"vars":["s","label"]}}"#;
        ("200 OK", late.to_vec(), 1)
    } else {
        match query(data.snapshot(), &q, &QueryOptions::default()) {
            Ok(res) => {
                let row_count = res.table().len();
                let mut out = Vec::new();
                write_solutions(&res, SolutionsFormat::Json, &mut out, None).unwrap();
                ("200 OK", out, row_count)
            }
            Err(e) => (
                "400 Bad Request",
                format!("query failed: {e}").into_bytes(),
                0,
            ),
        }
    };

    requests.lock().unwrap().push(RecordedRequest {
        query: q,
        rows_returned,
    });

    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/sparql-results+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp_body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&resp_body);
}

fn service_opts() -> QueryOptions {
    QueryOptions {
        allow_service: true,
        outbound: OutboundPolicy {
            allow_private: true,
            ..OutboundPolicy::default()
        },
        ..QueryOptions::default()
    }
}

fn sorted_bag(store: &Store, q: &str, opts: &QueryOptions) -> Vec<Vec<Option<String>>> {
    let r = query(store.snapshot(), q, opts).unwrap();
    let rows = r.rows().unwrap();
    let mut out: Vec<Vec<Option<String>>> = (0..rows.len())
        .map(|i| {
            rows.row(i)
                .unwrap()
                .values()
                .iter()
                .map(|t| t.as_ref().map(Term::to_string))
                .collect()
        })
        .collect();
    out.sort();
    out
}

fn sorted_bag_cursor(store: &Store, q: &str, opts: &QueryOptions) -> Vec<Vec<Option<String>>> {
    let copts = CursorOptions {
        fallback: FallbackPolicy::RejectMaterialization,
        ..CursorOptions::default()
    };
    let mut cursor = select_cursor(store.snapshot(), q, opts, &copts).unwrap();
    let mut out = Vec::new();
    while let Some(batch) = cursor.next_batch().unwrap() {
        for i in 0..batch.len() {
            let row = batch.row(i).unwrap();
            out.push(
                row.values()
                    .iter()
                    .map(|t| t.as_ref().map(Term::to_string))
                    .collect(),
            );
        }
    }
    out.sort();
    out
}

fn opts_without_bound(base: &QueryOptions) -> QueryOptions {
    let mut o = base.clone();
    o.optimizations = Some(Optimizations::ALL.disable("bound_service").unwrap());
    o
}

/// Selective join: 10 local IRIs against a 10,000-row remote dataset pushes a single
/// `VALUES` chunk, transfers only 10 matching remote rows instead of 10,000, and returns
/// exact bag results (both eager and strict streaming cursor).
#[test]
fn selective_join_pushes_values_and_matches_non_bound_10_vs_10000() {
    let mut remote_nt = String::with_capacity(10_000 * 64);
    for i in 0..10_000 {
        remote_nt.push_str(&format!("<urn:item/{i}> <urn:label> \"Item {i}\" .\n"));
    }
    let remote_store = store_from_nt(&remote_nt);
    let mock = MockServiceHandler::start(remote_store);

    let mut local_nt = String::new();
    for i in [7, 42, 128, 512, 1024, 2048, 4096, 7777, 8888, 9999] {
        local_nt.push_str(&format!("<urn:item/{i}> <urn:kind> <urn:Target> .\n"));
    }
    let local_store = store_from_nt(&local_nt);

    let q = format!(
        "SELECT ?s ?label WHERE {{ ?s <urn:kind> <urn:Target> . SERVICE <{}> {{ ?s <urn:label> ?label }} }}",
        mock.url()
    );
    let opts = service_opts();

    // Baseline (non-bound SERVICE) pulls all 10,000 remote rows.
    let baseline = sorted_bag(&local_store, &q, &opts_without_bound(&opts));
    let baseline_reqs = mock.reset();
    assert_eq!(baseline_reqs.len(), 1);
    assert_eq!(baseline_reqs[0].rows_returned, 10_000);
    assert!(!baseline_reqs[0].query.contains("VALUES"));

    // Bound join pushes VALUES and pulls only 10 rows!
    let bound = sorted_bag(&local_store, &q, &opts);
    let bound_reqs = mock.reset();
    assert_eq!(bound, baseline);
    assert_eq!(bound.len(), 10);
    assert_eq!(bound_reqs.len(), 1);
    assert!(
        bound_reqs[0].query.contains("VALUES"),
        "{}",
        bound_reqs[0].query
    );
    assert_eq!(bound_reqs[0].rows_returned, 10);

    // Strict streaming cursor (`RejectMaterialization`) also uses BoundService cleanly.
    let streamed = sorted_bag_cursor(&local_store, &q, &opts);
    let streamed_reqs = mock.reset();
    assert_eq!(streamed, baseline);
    assert_eq!(streamed_reqs.len(), 1);
    assert_eq!(streamed_reqs[0].rows_returned, 10);

    // EXPLAIN and executed plan report BoundService operator and counters.
    let (_, plan) = explain(local_store.snapshot(), &q, &opts).unwrap();
    let explain_json = serde_json::to_string(&plan).unwrap();
    assert!(explain_json.contains("\"BoundService\""), "{explain_json}");

    let exec_res = query(local_store.snapshot(), &q, &opts).unwrap();
    let json = serde_json::to_string(exec_res.plan()).unwrap();
    assert!(json.contains("\"BoundService\""), "{json}");
    assert!(json.contains("\"boundServiceKeys\":10"), "{json}");
    assert!(json.contains("\"boundServiceChunks\":1"), "{json}");
    assert!(json.contains("\"boundServiceRequests\":1"), "{json}");
    assert!(json.contains("\"boundServiceRemoteRows\":10"), "{json}");
}

/// Duplicate left-side keys are deduplicated inside a single `VALUES` request and exact
/// local + remote bag multiplicity is restored. When distinct keys exceed a single
/// `service_bulk_size` chunk, execution falls back cleanly to a single un-chunked request
/// to preserve single-observation atomicity.
#[test]
fn duplicate_left_keys_deduplicated_and_single_chunk_cap_enforced() {
    let mut remote_nt = String::new();
    for i in 0..500usize {
        remote_nt.push_str(&format!("<urn:k/{i}> <urn:r> \"r1-{i}\" .\n"));
        if i.is_multiple_of(2) {
            remote_nt.push_str(&format!("<urn:k/{i}> <urn:r> \"r2-{i}\" .\n"));
        }
    }
    let remote_store = store_from_nt(&remote_nt);
    let mock = MockServiceHandler::start(remote_store);

    // 14 distinct keys + 1 missing key = 15 distinct keys, appearing with multiplicity 1..=3
    // (>30 left rows total).
    let mut local_nt = String::new();
    for i in 0..14 {
        let copies = (i % 3) + 1;
        for c in 0..copies {
            local_nt.push_str(&format!("<urn:k/{i}> <urn:tag> \"t{c}\" .\n"));
        }
    }
    local_nt.push_str("<urn:k/missing> <urn:tag> \"t0\" .\n");
    let local_store = store_from_nt(&local_nt);

    let q = format!(
        "SELECT ?s ?tag ?r WHERE {{ ?s <urn:tag> ?tag . SERVICE <{}> {{ ?s <urn:r> ?r }} }}",
        mock.url()
    );

    // 1. Fits in a single VALUES chunk (`service_bulk_size = 20 >= 15`): sends 1 VALUES
    // request with each distinct key once and returns only the 21 matching remote rows.
    let mut single_opts = service_opts();
    single_opts.outbound.service_bulk_size = 20;

    let baseline = sorted_bag(&local_store, &q, &opts_without_bound(&single_opts));
    mock.reset();

    let bound = sorted_bag(&local_store, &q, &single_opts);
    let reqs = mock.reset();

    assert_eq!(bound, baseline);
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].query.contains("VALUES"), "{}", reqs[0].query);
    for i in 0..14 {
        let needle = format!("<urn:k/{i}>");
        assert_eq!(
            reqs[0].query.matches(&needle).count(),
            1,
            "key {needle} should be sent exactly once"
        );
    }
    assert_eq!(reqs[0].rows_returned, 21);

    // 2. Exceeds single chunk (`service_bulk_size = 4 < 15`): falls back cleanly to 1
    // atomic un-chunked request (never splits into multiple non-atomic HTTP requests).
    let mut capped_opts = service_opts();
    capped_opts.outbound.service_bulk_size = 4;
    let fallback_res = query(local_store.snapshot(), &q, &capped_opts).unwrap();
    let fallback_reqs = mock.reset();
    let fallback_plan = serde_json::to_string(fallback_res.plan()).unwrap();
    assert_eq!(fallback_reqs.len(), 1, "must stay single atomic request");
    assert!(
        !fallback_reqs[0].query.contains("VALUES"),
        "exceeding single chunk must fall back cleanly"
    );
    assert!(
        fallback_plan.contains("distinct keys exceed single VALUES chunk"),
        "{fallback_plan}"
    );
    assert_eq!(sorted_bag(&local_store, &q, &capped_opts), baseline);
}

/// Invalid lenient IRIs (SPARQL injection payloads) and SPARQL 1.2 directional literals
/// (`@ar--rtl`) are rejected by key validation and fall back cleanly to the un-chunked
/// `SERVICE` query without injecting or emitting unsupported syntax.
#[test]
fn invalid_iri_injection_and_directional_literals_fall_back_cleanly() {
    let remote_store = store_from_nt(
        "<urn:safe/1> <urn:val> \"safe\" .\n\
         <urn:secret> <urn:val> \"secret\" .\n",
    );
    let mock = MockServiceHandler::start(remote_store);
    let opts = service_opts();

    // 1. Lenient invalid IRI containing SPARQL injection payload.
    let local_inj = Store::in_memory(StoreOptions::default());
    {
        let mut w = local_inj.write();
        let evil = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked(
                "http://evil.example/a> } UNION { ?s <urn:val> ?v } #",
            )))
            .unwrap();
        let safe = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:safe/1")))
            .unwrap();
        let pred = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:k")))
            .unwrap();
        let one = w.intern(&Term::Literal(Literal::from(1i64))).unwrap();
        w.insert([evil, pred, one, Id::DEFAULT_GRAPH]).unwrap();
        w.insert([safe, pred, one, Id::DEFAULT_GRAPH]).unwrap();
        w.commit().unwrap();
    }
    let q_inj = format!(
        "SELECT ?s ?v WHERE {{ ?s <urn:k> 1 . SERVICE <{}> {{ ?s <urn:val> ?v }} }}",
        mock.url()
    );
    let baseline_inj = sorted_bag(&local_inj, &q_inj, &opts_without_bound(&opts));
    mock.reset();

    let res_inj = query(local_inj.snapshot(), &q_inj, &opts).unwrap();
    let reqs_inj = mock.reset();
    let plan_inj = serde_json::to_string(res_inj.plan()).unwrap();
    assert_eq!(reqs_inj.len(), 1);
    assert!(
        !reqs_inj[0].query.contains("VALUES"),
        "invalid IRI must not be formatted into VALUES: {}",
        reqs_inj[0].query
    );
    assert!(
        !reqs_inj[0].query.contains("evil.example"),
        "injection payload must never reach remote query: {}",
        reqs_inj[0].query
    );
    assert!(plan_inj.contains("unsupported key term"), "{plan_inj}");
    assert_eq!(sorted_bag(&local_inj, &q_inj, &opts), baseline_inj);

    // 2. SPARQL 1.2 directional language-tagged literal (`@ar--rtl`).
    let dir_lit =
        Literal::new_directional_language_tagged_literal("مرحبا", "ar", BaseDirection::Rtl)
            .unwrap();
    let remote_dir = Store::in_memory(StoreOptions::default());
    {
        let mut w = remote_dir.write();
        let s = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:doc/1")))
            .unwrap();
        let p = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:greeting")))
            .unwrap();
        let o = w.intern(&Term::Literal(dir_lit.clone())).unwrap();
        w.insert([s, p, o, Id::DEFAULT_GRAPH]).unwrap();
        w.commit().unwrap();
    }
    let mock_dir = MockServiceHandler::start(Arc::new(remote_dir));

    let local_dir = Store::in_memory(StoreOptions::default());
    {
        let mut w = local_dir.write();
        let s = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:req/1")))
            .unwrap();
        let p = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:want")))
            .unwrap();
        let o = w.intern(&Term::Literal(dir_lit)).unwrap();
        w.insert([s, p, o, Id::DEFAULT_GRAPH]).unwrap();
        w.commit().unwrap();
    }
    let q_dir = format!(
        "SELECT ?req ?doc ?g WHERE {{ ?req <urn:want> ?g . SERVICE <{}> {{ ?doc <urn:greeting> ?g }} }}",
        mock_dir.url()
    );
    let baseline_dir = sorted_bag(&local_dir, &q_dir, &opts_without_bound(&opts));
    mock_dir.reset();

    let res_dir = query(local_dir.snapshot(), &q_dir, &opts).unwrap();
    let reqs_dir = mock_dir.reset();
    let plan_dir = serde_json::to_string(res_dir.plan()).unwrap();
    assert_eq!(reqs_dir.len(), 1);
    assert!(
        !reqs_dir[0].query.contains("VALUES"),
        "directional literal must fall back for SPARQL 1.1 compatibility: {}",
        reqs_dir[0].query
    );
    assert!(plan_dir.contains("unsupported key term"), "{plan_dir}");
    assert_eq!(sorted_bag(&local_dir, &q_dir, &opts), baseline_dir);
}

/// Dependent operators (`apf:strSplit`, `text:query`) consuming variables bound by a
/// `SERVICE` leaf keep access to those bindings when `BoundService` runs.
#[test]
fn dependent_operators_receive_service_bound_variables() {
    let remote_store = store_from_nt(
        "<urn:k/1> <urn:query> \"alpha,beta\" .\n\
         <urn:k/2> <urn:query> \"gamma,delta\" .\n",
    );
    let mock = MockServiceHandler::start(remote_store);
    let local_store = store_from_nt("");
    let opts = service_opts();

    let q_apf = format!(
        "PREFIX apf: <http://jena.apache.org/ARQ/property#> \
         SELECT ?k ?part WHERE {{ \
           VALUES ?k {{ <urn:k/1> }} \
           SERVICE <{}> {{ ?k <urn:query> ?q }} \
           ?part apf:strSplit (?q \",\") \
         }}",
        mock.url()
    );
    let baseline = sorted_bag(&local_store, &q_apf, &opts_without_bound(&opts));
    mock.reset();
    let bound = sorted_bag(&local_store, &q_apf, &opts);
    let reqs = mock.reset();
    assert_eq!(bound, baseline);
    assert_eq!(bound.len(), 2);
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].query.contains("VALUES"), "{}", reqs[0].query);
    assert_eq!(reqs[0].rows_returned, 1);
}

#[cfg(feature = "text")]
#[test]
fn text_query_dependent_operator_receives_service_bound_query_variable() {
    use sparkles_core::text::TextConfig;

    let remote_store = store_from_nt(
        "<urn:k/1> <urn:query> \"fox\" .\n\
         <urn:k/2> <urn:query> \"bear\" .\n",
    );
    let mock = MockServiceHandler::start(remote_store);

    let local_store = store_from_nt(
        "<urn:doc/1> <http://www.w3.org/2000/01/rdf-schema#label> \"The Quick Brown Fox\" .\n\
         <urn:doc/2> <http://www.w3.org/2000/01/rdf-schema#label> \"Brown Bears\" .\n",
    );
    local_store.enable_text(TextConfig::default()).unwrap();

    let q = format!(
        "PREFIX text: <http://jena.apache.org/text#> \
         SELECT ?k ?s WHERE {{ \
           VALUES ?k {{ <urn:k/1> }} \
           SERVICE <{}> {{ ?k <urn:query> ?q }} \
           (?s ?score) text:query (?q 1) \
         }}",
        mock.url()
    );
    let opts = service_opts();

    let baseline = sorted_bag(&local_store, &q, &opts_without_bound(&opts));
    mock.reset();
    let bound = sorted_bag(&local_store, &q, &opts);
    let reqs = mock.reset();
    assert_eq!(bound, baseline);
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[0][1].as_deref(), Some("<urn:doc/1>"));
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].query.contains("VALUES"), "{}", reqs[0].query);
    assert_eq!(reqs[0].rows_returned, 1);
}

/// Unbound join keys on the left preserve exact SPARQL join compatibility:
/// - When all shared keys have an `UNDEF` row, fall back cleanly to un-chunked `SERVICE`.
/// - When a subset of shared keys is always bound, push only the always-bound subset and
///   join compatibly on the partially-unbound variable locally.
#[test]
fn unbound_join_keys_preserve_exact_sparql_compatibility() {
    let mut remote_nt = String::new();
    for i in 0..50 {
        remote_nt.push_str(&format!(
            "<urn:s/{i}> <urn:p/a> \"a-{i}\" .\n<urn:s/{i}> <urn:p/b> \"b-{i}\" .\n"
        ));
    }
    let remote_store = store_from_nt(&remote_nt);
    let mock = MockServiceHandler::start(remote_store);
    let local_store = store_from_nt("");
    let opts = service_opts();

    let q_single_undef = format!(
        "SELECT ?tag ?s ?p ?o WHERE {{ \
           VALUES (?tag ?s) {{ (\"bound\" <urn:s/3>) (\"any\" UNDEF) }} \
           SERVICE <{}> {{ ?s ?p ?o }} \
         }}",
        mock.url()
    );
    let baseline = sorted_bag(&local_store, &q_single_undef, &opts_without_bound(&opts));
    mock.reset();

    let bound = sorted_bag(&local_store, &q_single_undef, &opts);
    let reqs = mock.reset();
    assert_eq!(bound, baseline);
    assert_eq!(bound.len(), 102);
    assert_eq!(reqs.len(), 1);
    assert!(
        !reqs[0].query.contains("VALUES"),
        "unbound key must fall back"
    );

    let q_partial_undef = format!(
        "SELECT ?tag ?s ?p ?o WHERE {{ \
           VALUES (?tag ?s ?p) {{ (\"exact\" <urn:s/1> <urn:p/a>) (\"wild-p\" <urn:s/2> UNDEF) }} \
           SERVICE <{}> {{ ?s ?p ?o }} \
         }}",
        mock.url()
    );
    let baseline2 = sorted_bag(&local_store, &q_partial_undef, &opts_without_bound(&opts));
    mock.reset();

    let bound2 = sorted_bag(&local_store, &q_partial_undef, &opts);
    let reqs2 = mock.reset();
    assert_eq!(bound2, baseline2);
    assert_eq!(bound2.len(), 3);
    assert_eq!(reqs2.len(), 1);
    assert!(reqs2[0].query.contains("VALUES"), "{}", reqs2[0].query);
    assert!(!reqs2[0].query.contains("UNDEF"), "{}", reqs2[0].query);
    assert_eq!(reqs2[0].rows_returned, 4);
}

/// `OPTIONAL { SERVICE ... }` (with and without an OPTIONAL `FILTER`) pushes `VALUES`
/// and preserves every unmatched left row.
#[test]
fn optional_service_preserves_unmatched_rows_and_filter_condition() {
    let mut remote_nt = String::new();
    for i in 0..1_000 {
        remote_nt.push_str(&format!(
            "<urn:e/{i}> <urn:score> \"{}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
            i * 10
        ));
    }
    let remote_store = store_from_nt(&remote_nt);
    let mock = MockServiceHandler::start(remote_store);

    let mut local_nt = String::new();
    for i in [1, 2, 3, 4, 5] {
        local_nt.push_str(&format!(
            "<urn:e/{i}> <urn:min> \"25\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
        ));
    }
    for i in [2000, 2001, 2002, 2003, 2004] {
        local_nt.push_str(&format!(
            "<urn:e/{i}> <urn:min> \"25\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
        ));
    }
    let local_store = store_from_nt(&local_nt);
    let opts = service_opts();

    let q_opt = format!(
        "SELECT ?s ?sc WHERE {{ ?s <urn:min> ?min . OPTIONAL {{ SERVICE <{}> {{ ?s <urn:score> ?sc }} }} }}",
        mock.url()
    );
    let baseline = sorted_bag(&local_store, &q_opt, &opts_without_bound(&opts));
    mock.reset();

    let bound = sorted_bag(&local_store, &q_opt, &opts);
    let reqs = mock.reset();
    assert_eq!(bound, baseline);
    assert_eq!(bound.len(), 10);
    assert_eq!(bound.iter().filter(|r| r[1].is_none()).count(), 5);
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].query.contains("VALUES"));
    assert_eq!(reqs[0].rows_returned, 5);

    let q_opt_filter = format!(
        "SELECT ?s ?sc WHERE {{ ?s <urn:min> ?min . OPTIONAL {{ SERVICE <{}> {{ ?s <urn:score> ?sc }} FILTER(?sc > ?min) }} }}",
        mock.url()
    );
    let baseline_f = sorted_bag(&local_store, &q_opt_filter, &opts_without_bound(&opts));
    mock.reset();

    let bound_f = sorted_bag(&local_store, &q_opt_filter, &opts);
    let reqs_f = mock.reset();
    assert_eq!(bound_f, baseline_f);
    assert_eq!(bound_f.len(), 10);
    assert_eq!(bound_f.iter().filter(|r| r[1].is_some()).count(), 3);
    assert_eq!(reqs_f.len(), 1);
    assert!(reqs_f[0].query.contains("VALUES"));
    assert_eq!(reqs_f[0].rows_returned, 5);
}

#[test]
fn eager_bound_service_silent_propagates_reserved_time_and_slots() {
    let local = store_from_nt("<urn:a> <urn:kind> <urn:Target> .");
    let mock = MockServiceHandler::start(store_from_nt(
        "<urn:a> <urn:val> 1 . <urn:b> <urn:val> 2 . <urn:c> <urn:val> 3 .",
    ));
    let outer = format!(
        "SELECT * {{ SERVICE <{}> {{ ?s <urn:val> ?v }} }}",
        mock.url()
    );
    let bound = format!(
        "SELECT ?s ?v {{ ?s <urn:kind> <urn:Target> . SERVICE SILENT <{}> {{ ?s <urn:val> ?v }} }}",
        mock.url()
    );
    let cursor = CursorOptions {
        batch_rows: 1,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    for (seconds, slots) in [(8, 2), (12, 1)] {
        let mut opts = service_opts();
        opts.no_cache = true;
        opts.outbound.timeout = Duration::from_secs(8);
        opts.outbound.request_timeout = Duration::from_secs(seconds);
        opts.outbound.service_parallel_max = slots;
        let budget = sparkles_core::outbound::RequestBudget::new(&opts.outbound);
        opts.outbound_budget = Some(budget.clone());

        // Keep the response open so it reserves all the time or the only slot.
        let mut first = select_cursor(local.snapshot(), &outer, &opts, &cursor).unwrap();
        assert_eq!(first.next_batch().unwrap().unwrap().len(), 1);
        let left = Duration::from_secs(seconds - 8);
        assert_eq!(budget.remaining_time(), left);
        assert!(matches!(
            query(local.snapshot(), &bound, &opts),
            Err(Error::Timeout)
        ));
        assert_eq!(budget.remaining_time(), left);
        assert_eq!(mock.reset().len(), 1);

        // The same eager join can now push its single local key and return its match.
        drop(first);
        let result = query(local.snapshot(), &bound, &opts).unwrap();
        assert_eq!(result.len(), 1);
        let plan = serde_json::to_string(result.plan()).unwrap();
        assert!(plan.contains("\"BoundService\""), "{plan}");
        let sent = mock.reset();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].query.contains("VALUES"));
        assert_eq!(sent[0].rows_returned, 1);
    }
}

/// `SERVICE SILENT` error classification matches ordinary `SERVICE SILENT`:
/// - HTTP 500 -> suppressed into single unit solution (all left rows preserved with None).
/// - `allow_service = false` -> suppressed into single unit solution, matching non-bound!
/// - Non-`SILENT` HTTP 500 -> `Error::Service` propagates.
/// - `OutboundPolicy` refusal -> `Error::NotPermitted` propagates even under `SILENT`.
#[test]
fn service_silent_error_classification_matches_ordinary_service() {
    let mut remote_nt = String::new();
    let mut local_nt = String::new();
    for i in 0..6 {
        remote_nt.push_str(&format!("<urn:s/{i}> <urn:val> \"v{i}\" .\n"));
        local_nt.push_str(&format!("<urn:s/{i}> <urn:local> \"l{i}\" .\n"));
    }
    let remote_store = store_from_nt(&remote_nt);
    let local_store = store_from_nt(&local_nt);
    let mock = MockServiceHandler::start(remote_store);
    let opts = service_opts();

    let q_silent = format!(
        "SELECT ?s ?l ?v WHERE {{ ?s <urn:local> ?l . SERVICE SILENT <{}> {{ ?s <urn:val> ?v }} }}",
        mock.url()
    );
    let q_loud = format!(
        "SELECT ?s ?l ?v WHERE {{ ?s <urn:local> ?l . SERVICE <{}> {{ ?s <urn:val> ?v }} }}",
        mock.url()
    );

    // 1. Endpoint failure under SILENT matches non-bound.
    mock.set_fail_always(true);
    let baseline_fail = sorted_bag(&local_store, &q_silent, &opts_without_bound(&opts));
    mock.reset();
    let bound_fail = sorted_bag(&local_store, &q_silent, &opts);
    mock.reset();
    assert_eq!(bound_fail, baseline_fail);
    assert_eq!(bound_fail.len(), 6);
    assert!(bound_fail.iter().all(|r| r[2].is_none()));

    // 2. Non-SILENT propagates Error::Service.
    assert!(matches!(
        query(local_store.snapshot(), &q_loud, &opts),
        Err(Error::Service(_))
    ));
    mock.reset();

    // 3. `allow_service = false` under SILENT matches ordinary SERVICE SILENT (suppressed).
    mock.set_fail_always(false);
    let mut disabled = service_opts();
    disabled.allow_service = false;
    let baseline_disabled = sorted_bag(&local_store, &q_silent, &opts_without_bound(&disabled));
    let bound_disabled = sorted_bag(&local_store, &q_silent, &disabled);
    assert_eq!(bound_disabled, baseline_disabled);
    assert_eq!(bound_disabled.len(), 6);
    assert!(bound_disabled.iter().all(|r| r[2].is_none()));
    assert!(matches!(
        query(local_store.snapshot(), &q_loud, &disabled),
        Err(Error::Service(_))
    ));

    // 4. OutboundPolicy refusal is NEVER suppressed by SILENT.
    let mut restricted = service_opts();
    restricted.outbound.allow_private = false;
    restricted.outbound.allow = vec![Allow::Host("allowed.example".into())];
    assert!(matches!(
        query(local_store.snapshot(), &q_silent, &restricted),
        Err(Error::NotPermitted(_))
    ));
}

/// Blank-node scoping and all-blank-node fallback:
/// - All-blank-node left keys fall back to the ordinary `SERVICE` request (preserving
///   `SERVICE SILENT` unit-solution semantics and full `OutboundPolicy` checks).
/// - Remote blank-node identity is preserved in a single atomic request (both within a
///   single `VALUES` chunk and on fallback when distinct keys exceed one chunk).
#[test]
fn blank_node_scoping_and_all_blank_node_fallback_preserved() {
    let remote_nt = "\
<urn:s/0> <urn:addr> _:shared .\n\
<urn:s/1> <urn:addr> _:shared .\n\
<urn:s/2> <urn:addr> _:shared .\n\
<urn:s/3> <urn:addr> _:shared .\n\
_:b0 <urn:addr> \"from-remote-bnode\" .\n";
    let remote_store = store_from_nt(remote_nt);
    let mock = MockServiceHandler::start(remote_store);

    // 1. All-blank-node left keys contact the endpoint via fallback, matching non-bound
    // on success, OPTIONAL, SILENT failure, and blocked-endpoint refusal.
    let local_bnode = store_from_nt("_:b0 <urn:tag> \"local\" .\n");
    let q_bnode_inner = format!(
        "SELECT ?s ?a WHERE {{ ?s <urn:tag> \"local\" . SERVICE <{}> {{ ?s <urn:addr> ?a }} }}",
        mock.url()
    );
    let q_bnode_silent = format!(
        "SELECT ?s ?a WHERE {{ ?s <urn:tag> \"local\" . SERVICE SILENT <{}> {{ ?s <urn:addr> ?a }} }}",
        mock.url()
    );
    let q_bnode_opt = format!(
        "SELECT ?s ?a WHERE {{ ?s <urn:tag> \"local\" . OPTIONAL {{ SERVICE <{}> {{ ?s <urn:addr> ?a }} }} }}",
        mock.url()
    );
    let opts = service_opts();
    assert!(sorted_bag(&local_bnode, &q_bnode_inner, &opts).is_empty());
    let reqs = mock.reset();
    assert_eq!(
        reqs.len(),
        1,
        "all-blank-node keys must fall back to ordinary SERVICE"
    );
    assert!(!reqs[0].query.contains("VALUES"));

    // Under SILENT + failing endpoint, blank-node left row joins with Table::unit() (1 row!).
    mock.set_fail_always(true);
    let baseline_bnode_silent =
        sorted_bag(&local_bnode, &q_bnode_silent, &opts_without_bound(&opts));
    mock.reset();
    let bound_bnode_silent = sorted_bag(&local_bnode, &q_bnode_silent, &opts);
    mock.reset();
    assert_eq!(bound_bnode_silent, baseline_bnode_silent);
    assert_eq!(bound_bnode_silent.len(), 1);
    mock.set_fail_always(false);

    let opt_rows = sorted_bag(&local_bnode, &q_bnode_opt, &opts);
    mock.reset();
    assert_eq!(opt_rows.len(), 1);
    assert!(opt_rows[0][1].is_none());

    let mut blocked = service_opts();
    blocked.outbound.allow_private = false;
    assert!(matches!(
        query(local_bnode.snapshot(), &q_bnode_inner, &blocked),
        Err(Error::NotPermitted(_))
    ));

    // 2. Shared remote blank-node identity is preserved in 1 single request both within a
    // single VALUES chunk and on fallback when exceeding `service_bulk_size`.
    let local_four = store_from_nt(
        "<urn:s/0> <urn:k> 1 .\n<urn:s/1> <urn:k> 1 .\n<urn:s/2> <urn:k> 1 .\n<urn:s/3> <urn:k> 1 .\n",
    );
    let q_count_distinct = format!(
        "SELECT (COUNT(DISTINCT ?a) AS ?n) WHERE {{ ?s <urn:k> 1 . SERVICE <{}> {{ ?s <urn:addr> ?a }} }}",
        mock.url()
    );

    let res_single = sorted_bag(&local_four, &q_count_distinct, &opts);
    let reqs_single = mock.reset();
    assert_eq!(
        res_single,
        vec![vec![Some(
            "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".into()
        )]]
    );
    assert_eq!(reqs_single.len(), 1);
    assert!(reqs_single[0].query.contains("VALUES"));

    let mut small_chunk = service_opts();
    small_chunk.outbound.service_bulk_size = 2; // 4 > 2 -> single fallback request
    let res_fallback = sorted_bag(&local_four, &q_count_distinct, &small_chunk);
    let reqs_fallback = mock.reset();
    assert_eq!(res_fallback, res_single);
    assert_eq!(reqs_fallback.len(), 1);
    assert!(!reqs_fallback[0].query.contains("VALUES"));
}

/// Ineligible SERVICE algebra (OPTIONAL, UNION, MINUS, sub-select LIMIT, BIND) and
/// variable endpoints (`SERVICE ?ep`) stay on their existing paths.
#[test]
fn ineligible_algebra_and_variable_endpoint_stay_on_existing_paths() {
    let remote_nt = "\
<urn:s/1> <urn:p> \"p1\" ; <urn:q> \"q1\" .\n\
<urn:s/2> <urn:p> \"p2\" .\n";
    let local_nt = "<urn:s/1> <urn:tag> 1 .\n<urn:s/2> <urn:tag> 1 .\n";
    let remote_store = store_from_nt(remote_nt);
    let local_store = store_from_nt(local_nt);
    let mock = MockServiceHandler::start(remote_store);
    let opts = service_opts();

    let ineligible_bodies = [
        "?s <urn:p> ?p OPTIONAL { ?s <urn:q> ?q }",
        "{ ?s <urn:p> ?v } UNION { ?s <urn:q> ?v }",
        "?s <urn:p> ?p MINUS { ?s <urn:q> ?q }",
        "SELECT ?s ?p WHERE { ?s <urn:p> ?p } LIMIT 1",
        "?s <urn:p> ?p . BIND(CONCAT(?p, \"!\") AS ?b)",
    ];

    for body in ineligible_bodies {
        let q = format!(
            "SELECT * WHERE {{ ?s <urn:tag> 1 . SERVICE <{}> {{ {body} }} }}",
            mock.url()
        );
        let baseline = sorted_bag(&local_store, &q, &opts_without_bound(&opts));
        mock.reset();
        let actual = sorted_bag(&local_store, &q, &opts);
        let reqs = mock.reset();
        assert_eq!(actual, baseline, "body: {body}");
        assert_eq!(reqs.len(), 1, "body: {body}");
        assert!(
            !reqs[0].query.contains("VALUES"),
            "ineligible body should not push VALUES: {body} -> {}",
            reqs[0].query
        );
        let (_, plan) = explain(local_store.snapshot(), &q, &opts).unwrap();
        let json = serde_json::to_string(&plan).unwrap();
        assert!(!json.contains("\"BoundService\""), "body: {body}");
        mock.reset();
    }

    let q_var_ep = format!(
        "SELECT ?s ?p WHERE {{ VALUES (?s ?ep) {{ (<urn:s/1> <{}>) }} SERVICE ?ep {{ ?s <urn:p> ?p }} }}",
        mock.url()
    );
    let err = match query(local_store.snapshot(), &q_var_ep, &opts) {
        Ok(_) => panic!("expected Unsupported for variable endpoint"),
        Err(e) => e,
    };
    assert!(
        matches!(err, Error::Unsupported(_)),
        "expected Unsupported for variable endpoint, got {err:?}"
    );
    assert!(mock.reset().is_empty());
}

#[test]
fn strict_cursor_accepts_late_heads_and_preserves_local_memory_parent() {
    let remote_store = store_from_nt("<urn:item/7> <urn:label> \"Item 7\" .\n");
    let local_store = store_from_nt("<urn:item/7> <urn:kind> <urn:Target> .\n");
    let mock = MockServiceHandler::start(remote_store);
    mock.set_late_head_json(true);

    let q = format!(
        "SELECT ?s ?label WHERE {{ ?s <urn:kind> <urn:Target> . SERVICE <{}> {{ ?s <urn:label> ?label }} }}",
        mock.url()
    );
    let opts = service_opts();
    let strict = CursorOptions {
        fallback: FallbackPolicy::RejectMaterialization,
        ..CursorOptions::default()
    };
    let mut cursor = select_cursor(local_store.snapshot(), &q, &opts, &strict).unwrap();
    assert_eq!(cursor.next_batch().unwrap().unwrap().len(), 1);
    assert!(cursor.next_batch().unwrap().is_none());
    mock.reset();

    // 2. LocalEndpoints under strict cursor inherits memory_parent and refuses tight cap.
    struct Local(Arc<Store>);
    impl std::fmt::Debug for Local {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Local")
        }
    }
    impl LocalEndpoints for Local {
        fn resolve(&self, iri: &str) -> Option<sparkles_core::Result<LocalTarget>> {
            (iri == "http://local-tight.example/sparql").then(|| {
                Ok(LocalTarget {
                    snap: self.0.snapshot(),
                    options: QueryOptions::default(),
                    hold: None,
                })
            })
        }
    }
    let mut big_remote = String::new();
    let payload = "y".repeat(2048);
    for i in 0..40 {
        big_remote.push_str(&format!("<urn:x/1> <urn:p> \"{i}-{payload}\" .\n"));
    }
    let local_caller = store_from_nt("<urn:x/1> <urn:pick> 1 .\n");
    let local_callee = store_from_nt(&big_remote);
    let tight_opts = QueryOptions {
        allow_service: true,
        local_endpoints: Some(Arc::new(Local(local_callee))),
        max_memory_bytes: Some(16 * 1024),
        ..QueryOptions::default()
    };
    let q_local = "SELECT ?s ?o WHERE { ?s <urn:pick> 1 . SERVICE <http://local-tight.example/sparql> { ?s <urn:p> ?o } }";
    let mut cursor = select_cursor(local_caller.snapshot(), q_local, &tight_opts, &strict).unwrap();
    let err = match cursor.next_batch() {
        Err(e) => e,
        Ok(_) => panic!("tight memory budget must refuse via memory_parent"),
    };
    assert!(
        matches!(err, Error::BudgetExceeded(ref b) if b.kind == BudgetKind::Memory),
        "expected Memory BudgetExceeded, got {err:?}"
    );
}

/// Cumulative `max_rows_produced` work accounting counts staged remote rows once (no
/// double-counting per row) on `BoundService`.
#[test]
fn rows_produced_accounts_staged_remote_rows() {
    let mut remote_nt = String::new();
    for i in 0..50 {
        remote_nt.push_str(&format!("<urn:x/1> <urn:p> \"v{i}\" .\n"));
    }
    let remote_store = store_from_nt(&remote_nt);
    let local_store = store_from_nt("<urn:x/1> <urn:k> 1 .\n");
    let mock = MockServiceHandler::start(remote_store);

    let q = format!(
        "SELECT ?s ?v WHERE {{ ?s <urn:k> 1 . SERVICE <{}> {{ ?s <urn:p> ?v }} }}",
        mock.url()
    );
    // 1 left row + 50 staged remote rows + 50 joined rows + 50 projected rows = 151.
    // Must fail at 50 (while staging remote rows) and succeed at 160 (no quadratic/double count).
    let mut tight = service_opts();
    tight.max_rows_produced = Some(50);
    let err = match query(local_store.snapshot(), &q, &tight) {
        Ok(_) => panic!("expected RowsProduced BudgetExceeded"),
        Err(e) => e,
    };
    assert!(
        matches!(err, Error::BudgetExceeded(ref b) if b.kind == BudgetKind::RowsProduced),
        "expected RowsProduced BudgetExceeded, got {err:?}"
    );
    mock.reset();

    let mut exact = service_opts();
    exact.max_rows_produced = Some(160);
    let ok = sorted_bag(&local_store, &q, &exact);
    assert_eq!(ok.len(), 50);
}

/// An oversized or escape-heavy single first tuple exceeding 64 KiB falls back cleanly
/// (no first-tuple exemption).
#[test]
fn oversized_first_tuple_falls_back_cleanly() {
    // 40,000 raw control bytes (`\x07`) expand to 240,000 escaped bytes (\u0007 = 6 bytes),
    // far exceeding the 64 KiB serialized VALUES cap even as a single first tuple.
    let escape_heavy = "\x07".repeat(20_000);
    let lit = Literal::new_simple_literal(escape_heavy);
    let remote_store = Store::in_memory(StoreOptions::default());
    let local_store = Store::in_memory(StoreOptions::default());
    for (s, p, store) in [
        ("urn:r/1", "urn:val", &remote_store),
        ("urn:l/1", "urn:key", &local_store),
    ] {
        let mut w = store.write();
        let si = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked(s)))
            .unwrap();
        let pi = w
            .intern(&Term::NamedNode(NamedNode::new_unchecked(p)))
            .unwrap();
        let oi = w.intern(&Term::Literal(lit.clone())).unwrap();
        w.insert([si, pi, oi, Id::DEFAULT_GRAPH]).unwrap();
        w.commit().unwrap();
    }
    let mock = MockServiceHandler::start(Arc::new(remote_store));
    let q = format!(
        "SELECT ?l ?r WHERE {{ ?l <urn:key> ?k . SERVICE <{}> {{ ?r <urn:val> ?k }} }}",
        mock.url()
    );
    let opts = service_opts();
    let baseline = sorted_bag(&local_store, &q, &opts_without_bound(&opts));
    mock.reset();

    let res = query(local_store.snapshot(), &q, &opts).unwrap();
    let reqs = mock.reset();
    let plan = serde_json::to_string(res.plan()).unwrap();
    assert_eq!(reqs.len(), 1);
    assert!(
        !reqs[0].query.contains("VALUES"),
        "escape-heavy first tuple > 64 KiB must fall back cleanly"
    );
    assert!(
        plan.contains("distinct keys exceed single VALUES chunk"),
        "{plan}"
    );
    assert_eq!(sorted_bag(&local_store, &q, &opts), baseline);
}

/// `check_allowed` runs before decoding join keys so disabled `SERVICE SILENT` is not
/// masked by key-decoding memory limits, and `SILENT` fallback `project(out_vars)`
/// pre-admits newly materialized `UNDEF` columns.
#[test]
fn check_allowed_precedes_key_decode_and_silent_project_is_admitted() {
    let remote_store = store_from_nt("<urn:k/0> <urn:a> 1 .\n");
    let mock = MockServiceHandler::start(remote_store);

    // 1. Disabled SERVICE SILENT with large local keys: with `allow_service = true`, key
    // decoding exceeds the 12 KiB budget; with `allow_service = false`, `check_allowed`
    // runs before key decoding and returns unit-joined left rows cleanly.
    let mut local_big = String::new();
    let big = "z".repeat(4096);
    for i in 0..8 {
        local_big.push_str(&format!("<urn:k/{i}/{big}> <urn:tag> 1 .\n"));
    }
    let local_store = store_from_nt(&local_big);
    let q_disabled = format!(
        "SELECT ?s ?a WHERE {{ ?s <urn:tag> 1 . SERVICE SILENT <{}> {{ ?s <urn:a> ?a }} }}",
        mock.url()
    );
    let mut enabled_tight = service_opts();
    enabled_tight.max_memory_bytes = Some(12 * 1024);
    let err_decode = match query(local_store.snapshot(), &q_disabled, &enabled_tight) {
        Ok(_) => panic!("expected key decoding to hit 12 KiB budget when SERVICE is enabled"),
        Err(e) => e,
    };
    assert!(
        matches!(err_decode, Error::BudgetExceeded(ref b) if b.kind == BudgetKind::Memory),
        "expected Memory BudgetExceeded during key decode, got {err_decode:?}"
    );
    mock.reset();

    let mut disabled = service_opts();
    disabled.allow_service = false;
    disabled.max_memory_bytes = Some(12 * 1024);
    let res = query(local_store.snapshot(), &q_disabled, &disabled).unwrap();
    assert_eq!(res.table().len(), 8);
    assert!(
        res.table()
            .column(1)
            .unwrap()
            .iter()
            .all(|id| id.is_undef()),
        "remote-only column ?a must be UNDEF under disabled SERVICE SILENT"
    );
    assert!(mock.reset().is_empty());

    // 2. Wide SILENT fallback projection pre-admits new UNDEF columns under tight budget.
    let mut local_many = String::new();
    for i in 0..400 {
        local_many.push_str(&format!("<urn:n/{i}> <urn:tag> 1 .\n"));
    }
    let local_many_store = store_from_nt(&local_many);
    let q_wide = format!(
        "SELECT ?s ?a ?b ?c ?d ?e ?f ?g ?h WHERE {{ \
           ?s <urn:tag> 1 . \
           SERVICE SILENT <{}> {{ \
             ?s <urn:a> ?a ; <urn:b> ?b ; <urn:c> ?c ; <urn:d> ?d ; \
                <urn:e> ?e ; <urn:f> ?f ; <urn:g> ?g ; <urn:h> ?h \
           }} \
         }}",
        mock.url()
    );
    let mut tight = service_opts();
    tight.allow_service = false;
    // 400 rows * 8 missing UNDEF columns * 8 bytes = 25,600 bytes > 16 KiB cap.
    tight.max_memory_bytes = Some(16 * 1024);
    let err = match query(local_many_store.snapshot(), &q_wide, &tight) {
        Ok(_) => panic!("expected Memory BudgetExceeded on wide SILENT projection"),
        Err(e) => e,
    };
    assert!(
        matches!(err, Error::BudgetExceeded(ref b) if b.kind == BudgetKind::Memory),
        "expected Memory BudgetExceeded, got {err:?}"
    );
}

/// Memory budget charging via `QueryPool` / `max_memory_bytes` refuses oversized
/// deduplication / remote result buffers cleanly, even under `SERVICE SILENT`.
#[test]
fn memory_budget_refuses_oversized_bound_service_even_when_silent() {
    const ROWS: usize = 80;
    let big = "x".repeat(4096);
    let silent = |mock: &MockServiceHandler| {
        format!(
            "SELECT ?s ?v WHERE {{ ?s <urn:k> 1 . SERVICE SILENT <{}> {{ ?s <urn:v> ?v }} }}",
            mock.url()
        )
    };
    // every key fits one bound request
    let bound_opts = || {
        let mut opts = service_opts();
        opts.outbound.service_bulk_size = ROWS;
        opts.outbound.service_bulk_max = ROWS;
        opts
    };
    let assert_refused = |local: &Store, q: &str| {
        let mut opts = bound_opts();
        opts.pool = Some(QueryPool::new(64 * 1024));
        opts.max_memory_bytes = Some(64 * 1024);
        let err = match query(local.snapshot(), q, &opts) {
            Ok(r) => panic!("expected Memory BudgetExceeded, got {} rows", r.len()),
            Err(e) => e,
        };
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(ref b) if b.kind == BudgetKind::Memory
            ),
            "expected Memory BudgetExceeded, got {err:?}"
        );
    };

    // 1. Long local keys exceed the budget in the deduplication buffers, before a request.
    let local_nt: String = (0..ROWS)
        .map(|i| format!("<urn:big/{i}/{big}> <urn:k> 1 .\n"))
        .collect();
    let mock = MockServiceHandler::start(store_from_nt(""));
    assert_refused(&store_from_nt(&local_nt), &silent(&mock));
    assert!(mock.reset().is_empty(), "the keys alone exceed the budget");

    // 2. Short keys fit, and the endpoint's answer is what exceeds the budget. `SILENT`
    // hides an endpoint's failure and must not turn this refusal into unbound rows.
    let mut local_nt = String::new();
    let mut remote_nt = String::new();
    for i in 0..ROWS {
        local_nt.push_str(&format!("<urn:k/{i}> <urn:k> 1 .\n"));
        remote_nt.push_str(&format!("<urn:k/{i}> <urn:v> \"{i}{big}\" .\n"));
    }
    let local_store = store_from_nt(&local_nt);
    let mock = MockServiceHandler::start(store_from_nt(&remote_nt));
    let q = silent(&mock);
    // the same query answers every row when memory allows it
    let rows = query(local_store.snapshot(), &q, &bound_opts()).unwrap();
    assert_eq!(rows.len(), ROWS);
    assert!(
        rows.table()
            .column(1)
            .unwrap()
            .iter()
            .all(|v| !v.is_undef())
    );
    mock.reset();
    assert_refused(&local_store, &q);
    let requests = mock.reset();
    assert_eq!(requests.len(), 1, "the refusal must come from the answer");
    assert!(requests[0].query.contains("VALUES"), "{requests:?}");
    assert_eq!(requests[0].rows_returned, ROWS);
    // and an endpoint failure under the same budget is still hidden
    mock.set_fail_always(true);
    let mut opts = bound_opts();
    opts.max_memory_bytes = Some(64 * 1024);
    let rows = query(local_store.snapshot(), &q, &opts).unwrap();
    assert_eq!(rows.len(), ROWS);
    assert!(rows.table().column(1).unwrap().iter().all(|v| v.is_undef()));
}

/// In-process `LocalEndpoints` federation works identically with bound joins.
#[test]
fn local_endpoints_bound_join_matches_non_bound() {
    struct Local(Arc<Store>);
    impl std::fmt::Debug for Local {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Local")
        }
    }
    impl LocalEndpoints for Local {
        fn resolve(&self, iri: &str) -> Option<sparkles_core::Result<LocalTarget>> {
            (iri == "http://local.example/sparql").then(|| {
                Ok(LocalTarget {
                    snap: self.0.snapshot(),
                    options: QueryOptions::default(),
                    hold: None,
                })
            })
        }
    }

    let mut remote_nt = String::new();
    for i in 0..200 {
        remote_nt.push_str(&format!("<urn:x/{i}> <urn:name> \"n{i}\" .\n"));
    }
    let remote_store = store_from_nt(&remote_nt);
    let local_store = store_from_nt(
        "<urn:x/3> <urn:pick> 1 .\n<urn:x/19> <urn:pick> 1 .\n<urn:x/999> <urn:pick> 1 .\n",
    );

    let opts = QueryOptions {
        allow_service: true,
        local_endpoints: Some(Arc::new(Local(remote_store))),
        ..QueryOptions::default()
    };

    for q in [
        "SELECT ?s ?n WHERE { ?s <urn:pick> 1 . SERVICE <http://local.example/sparql> { ?s <urn:name> ?n } }",
        "SELECT ?s ?n WHERE { ?s <urn:pick> 1 . OPTIONAL { SERVICE <http://local.example/sparql> { ?s <urn:name> ?n } } }",
    ] {
        let baseline = sorted_bag(&local_store, q, &opts_without_bound(&opts));
        let bound = sorted_bag(&local_store, q, &opts);
        assert_eq!(bound, baseline, "{q}");
        let (_, plan) = explain(local_store.snapshot(), q, &opts).unwrap();
        let json = serde_json::to_string(&plan).unwrap();
        assert!(json.contains("\"BoundService\""), "{json}");
    }
}

fn c29_local_guard(bound: bool) {
    use sparkles_core::access::{
        Decider, Exemptions, GraphAccess, Graphs, GuardDecision, GuardSnapshot, Preparation,
    };
    struct Guard(Arc<AtomicBool>);
    impl GuardDecision for Guard {
        fn exempt(&self, _: &Arc<sparkles_core::store::Snapshot>) -> Vec<String> {
            panic!("SERVICE used the legacy guard");
        }
        fn exempt_controlled(
            &self,
            _: &GuardSnapshot<'_>,
            prep: &Preparation,
        ) -> sparkles_core::Result<Exemptions> {
            self.0.store(true, Ordering::Relaxed);
            // Fits the callee alone, but the caller already holds plan storage.
            let _all_remaining = prep.reserve(prep.limit() - prep.used())?;
            panic!("SERVICE guard bypassed its caller's ledger")
        }
    }
    struct Local(Arc<Store>, Arc<AtomicBool>);
    impl std::fmt::Debug for Local {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Local")
        }
    }
    impl LocalEndpoints for Local {
        fn resolve(&self, _: &str) -> Option<sparkles_core::Result<LocalTarget>> {
            Some(Ok(LocalTarget {
                snap: self.0.snapshot(),
                options: QueryOptions {
                    graphs: Some(Arc::new(GraphAccess::graphs(
                        Graphs::All.guarded_by("urn:*", Decider(Arc::new(Guard(self.1.clone())))),
                        Graphs::none(),
                    ))),
                    ..Default::default()
                },
                hold: None,
            }))
        }
    }
    let called = Arc::new(AtomicBool::new(false));
    let s = store_from_nt("<urn:x> <urn:pick> 1 .\n");
    let pool = QueryPool::new(32 << 20);
    let opts = QueryOptions {
        allow_service: true,
        max_memory_bytes: Some(4 << 20),
        pool: Some(pool.clone()),
        local_endpoints: Some(Arc::new(Local(s.clone(), called.clone()))),
        ..Default::default()
    };
    let query = if bound {
        "SELECT ?s ?n WHERE { ?s <urn:pick> 1 . SERVICE <http://local.example/sparql> { ?s <urn:name> ?n } }"
    } else {
        "SELECT ?s ?n WHERE { SERVICE <http://local.example/sparql> { ?s <urn:name> ?n } }"
    };
    let mut cursor = select_cursor(s.snapshot(), query, &opts, &Default::default()).unwrap();
    assert_eq!(
        serde_json::to_string(cursor.plan())
            .unwrap()
            .contains("BoundService"),
        bound
    );
    let result = cursor.next_batch();
    assert!(called.load(Ordering::Relaxed));
    assert!(
        matches!(result, Err(Error::BudgetExceeded(ref b)) if b.kind == BudgetKind::Memory),
        "{:?}",
        result.err()
    );
    drop(cursor);
    assert_eq!(pool.granted(), 0);
}

#[test]
fn c29_ordinary_service_admits_guard_against_caller() {
    c29_local_guard(false);
}

#[test]
fn c29_bound_service_admits_guard_against_caller() {
    c29_local_guard(true);
}

/// The pattern of a SERVICE call is written back as text, which must keep the grouping
/// of its expressions: `(3 + 1) * 2` is 8, and `3 + 1 * 2` is 5.
#[test]
fn service_expressions_keep_their_grouping() {
    let remote = store_from_nt("<urn:s> <urn:p> 3 .");
    let server = MockServiceHandler::start(remote);
    let local = store_from_nt("");
    for (expression, expected) in [
        ("(?v + 1) * 2", "8"),
        ("10 - (?v - 1)", "8"),
        ("-(?v + 1)", "-4"),
    ] {
        let q = format!(
            "SELECT ?r {{ SERVICE <{}> {{ ?s <urn:p> ?v BIND({expression} AS ?r) }} }}",
            server.url()
        );
        let rows = sorted_bag(&local, &q, &service_opts());
        assert_eq!(rows.len(), 1, "{expression}");
        let value = rows[0][0].as_deref().unwrap();
        assert!(
            value.starts_with(&format!("\"{expected}\"")),
            "{expression}: {value}"
        );
    }
}
