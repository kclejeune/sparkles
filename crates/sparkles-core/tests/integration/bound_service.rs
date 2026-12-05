//! Integration tests for R2-P2: automatic federated bound joins (`SERVICE` runtime
//! key pushdown / chunked `VALUES`).

use oxrdf::Term;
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
use std::sync::atomic::{AtomicUsize, Ordering};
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
}

impl MockServiceHandler {
    fn start(data: Arc<Store>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let fail_on_request = Arc::new(AtomicUsize::new(0));
        let request_counter = Arc::new(AtomicUsize::new(0));

        let (req_log, fail_at, counter) = (
            requests.clone(),
            fail_on_request.clone(),
            request_counter.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (data, req_log, fail_at, counter) = (
                    data.clone(),
                    req_log.clone(),
                    fail_at.clone(),
                    counter.clone(),
                );
                std::thread::spawn(move || {
                    handle_http(stream, &data, &req_log, &fail_at, &counter);
                });
            }
        });

        Self {
            port,
            requests,
            fail_on_request,
            request_counter,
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

    fn set_fail_on_nth(&self, nth: usize) {
        self.fail_on_request.store(nth, Ordering::SeqCst);
    }
}

fn handle_http(
    mut stream: TcpStream,
    data: &Store,
    requests: &Mutex<Vec<RecordedRequest>>,
    fail_on_request: &AtomicUsize,
    request_counter: &AtomicUsize,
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
    mock.reset();
}

/// Multi-chunk join deduplicates left keys per chunk and restores exact local + remote
/// bag multiplicity.
#[test]
fn duplicate_left_keys_deduplicated_and_multiplicity_restored_across_chunks() {
    let mut remote_nt = String::new();
    for i in 0..500usize {
        // Every even item has 2 remote labels; odd items have 1; items >= 200 are noise.
        remote_nt.push_str(&format!("<urn:k/{i}> <urn:r> \"r1-{i}\" .\n"));
        if i.is_multiple_of(2) {
            remote_nt.push_str(&format!("<urn:k/{i}> <urn:r> \"r2-{i}\" .\n"));
        }
    }
    let remote_store = store_from_nt(&remote_nt);
    let mock = MockServiceHandler::start(remote_store);

    // 14 distinct keys on the left (plus 1 key absent from remote), with local multiplicity
    // of 1, 2, or 3 rows per key via distinct local tags.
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
    let mut opts = service_opts();
    opts.outbound.service_bulk_size = 4; // 15 distinct keys -> 4 chunks (4+4+4+3)

    let baseline = sorted_bag(&local_store, &q, &opts_without_bound(&opts));
    mock.reset();

    let bound = sorted_bag(&local_store, &q, &opts);
    let reqs = mock.reset();

    assert_eq!(bound, baseline);
    assert_eq!(
        reqs.len(),
        4,
        "15 distinct keys with bulk_size=4 => 4 chunks"
    );
    for r in &reqs {
        assert!(r.query.contains("VALUES"), "{}", r.query);
    }
    // Verify each distinct key was sent at most once across all chunks (no duplicates sent).
    for i in 0..14 {
        let needle = format!("<urn:k/{i}>");
        let mentions: usize = reqs.iter().map(|r| r.query.matches(&needle).count()).sum();
        assert_eq!(mentions, 1, "key {needle} should be sent exactly once");
    }
    let total_remote: usize = reqs.iter().map(|r| r.rows_returned).sum();
    // 7 even keys * 2 + 7 odd keys * 1 = 21 remote rows (vs 750 in remote store).
    assert_eq!(total_remote, 21);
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

    // Case 1: Single join key `?s` has an UNDEF left row -> must match ALL 100 remote rows
    // for the unbound left row plus 2 rows for `<urn:s/3>`.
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

    // Case 2: Two shared join keys (`?s`, `?p`), where `?s` is always bound on the left and
    // `?p` is UNDEF on one left row -> pushes VALUES on `?s` only, transfers only 4 remote rows
    // (2 for s/1, 2 for s/2) instead of 100, and matches `?p = UNDEF` compatibly!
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
    assert_eq!(bound2.len(), 3); // 1 for (s/1, p/a) + 2 for (s/2, UNDEF)
    assert_eq!(reqs2.len(), 1);
    assert!(reqs2[0].query.contains("VALUES"), "{}", reqs2[0].query);
    assert!(!reqs2[0].query.contains("UNDEF"), "{}", reqs2[0].query);
    assert_eq!(reqs2[0].rows_returned, 4);
}

/// `OPTIONAL { SERVICE ... }` (with and without an OPTIONAL `FILTER`) pushes `VALUES`
/// chunks and preserves every unmatched left row.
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

    // 5 existing remote keys + 5 absent remote keys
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

    // Plain OPTIONAL { SERVICE ... }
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

    // OPTIONAL { SERVICE ... FILTER(?sc > ?min) }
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
    // Only e/3 (30), e/4 (40), e/5 (50) exceed 25; 7 rows remain unmatched.
    assert_eq!(bound_f.iter().filter(|r| r[1].is_some()).count(), 3);
    assert_eq!(reqs_f.len(), 1);
    assert!(reqs_f[0].query.contains("VALUES"));
    assert_eq!(reqs_f[0].rows_returned, 5);
}

/// `SERVICE SILENT` handles both full and multi-chunk partial failures atomically, while
/// non-`SILENT` errors and policy refusals always propagate.
#[test]
fn service_silent_handles_full_and_partial_multi_chunk_failures_atomically() {
    let mut remote_nt = String::new();
    let mut local_nt = String::new();
    for i in 0..9 {
        remote_nt.push_str(&format!("<urn:s/{i}> <urn:val> \"v{i}\" .\n"));
        local_nt.push_str(&format!("<urn:s/{i}> <urn:local> \"l{i}\" .\n"));
    }
    let remote_store = store_from_nt(&remote_nt);
    let local_store = store_from_nt(&local_nt);
    let mock = MockServiceHandler::start(remote_store);

    let mut opts = service_opts();
    opts.outbound.service_bulk_size = 3; // 9 keys -> 3 chunks

    let q_silent = format!(
        "SELECT ?s ?l ?v WHERE {{ ?s <urn:local> ?l . SERVICE SILENT <{}> {{ ?s <urn:val> ?v }} }}",
        mock.url()
    );
    let q_loud = format!(
        "SELECT ?s ?l ?v WHERE {{ ?s <urn:local> ?l . SERVICE <{}> {{ ?s <urn:val> ?v }} }}",
        mock.url()
    );

    // 1. Full endpoint failure under SILENT matches baseline (all 9 left rows kept with ?v = None).
    mock.set_fail_always(true);
    let baseline_fail = sorted_bag(&local_store, &q_silent, &opts_without_bound(&opts));
    mock.reset();
    let bound_fail = sorted_bag(&local_store, &q_silent, &opts);
    mock.reset();
    assert_eq!(bound_fail, baseline_fail);
    assert_eq!(bound_fail.len(), 9);
    assert!(bound_fail.iter().all(|r| r[2].is_none()));

    // 2. Non-SILENT propagates error.
    assert!(matches!(
        query(local_store.snapshot(), &q_loud, &opts),
        Err(Error::Service(_))
    ));
    mock.reset();

    // 3. Multi-chunk partial failure: chunk #1 succeeds (3 rows), chunk #2 returns HTTP 500.
    // Atomic SERVICE SILENT discards chunk #1's partial rows and returns all 9 left rows
    // with ?v = None (no partial mix!).
    mock.set_fail_on_nth(2);
    let partial_fail = sorted_bag(&local_store, &q_silent, &opts);
    let reqs = mock.reset();
    assert_eq!(reqs.len(), 2, "stops after failing chunk #2");
    assert_eq!(
        reqs[0].rows_returned, 3,
        "chunk #1 succeeded before chunk #2 failed"
    );
    assert_eq!(partial_fail.len(), 9);
    assert!(
        partial_fail.iter().all(|r| r[2].is_none()),
        "partial rows from chunk #1 must be discarded atomically under SILENT"
    );

    // 4. Outbound policy refusal (SSRF / allowlist) is NEVER suppressed by SILENT.
    mock.set_fail_always(false);
    let mut restricted = service_opts();
    restricted.outbound.allow_private = false;
    restricted.outbound.allow = vec![Allow::Host("allowed.example".into())];
    assert!(matches!(
        query(local_store.snapshot(), &q_silent, &restricted),
        Err(Error::NotPermitted(_))
    ));
}

/// Blank-node scoping:
/// - Local blank nodes never match remote blank nodes (and still enforce outbound policy).
/// - Multi-chunk runs returning remote blank nodes detect them and fall back to one
///   un-chunked request, preserving shared blank-node identity across chunks.
/// - Single-chunk runs returning remote blank nodes keep 1 request with 1 unified scope.
#[test]
fn blank_node_scoping_preserved_on_left_and_across_chunks() {
    // Remote dataset where two different subjects share the SAME remote blank node _:shared.
    let remote_nt = "\
<urn:s/0> <urn:addr> _:shared .\n\
<urn:s/1> <urn:addr> _:shared .\n\
<urn:s/2> <urn:addr> _:shared .\n\
<urn:s/3> <urn:addr> _:shared .\n\
_:b0 <urn:addr> \"from-remote-bnode\" .\n";
    let remote_store = store_from_nt(remote_nt);
    let mock = MockServiceHandler::start(remote_store);

    // 1. Local blank node joined with remote blank node -> 0 inner-join matches, 1 OPTIONAL row.
    let local_bnode = store_from_nt("_:b0 <urn:tag> \"local\" .\n");
    let q_bnode_inner = format!(
        "SELECT ?s ?a WHERE {{ ?s <urn:tag> \"local\" . SERVICE <{}> {{ ?s <urn:addr> ?a }} }}",
        mock.url()
    );
    let q_bnode_opt = format!(
        "SELECT ?s ?a WHERE {{ ?s <urn:tag> \"local\" . OPTIONAL {{ SERVICE <{}> {{ ?s <urn:addr> ?a }} }} }}",
        mock.url()
    );
    let opts = service_opts();
    assert!(sorted_bag(&local_bnode, &q_bnode_inner, &opts).is_empty());
    assert_eq!(
        mock.reset().len(),
        0,
        "all-blank-node keys send 0 HTTP requests"
    );
    let opt_rows = sorted_bag(&local_bnode, &q_bnode_opt, &opts);
    assert_eq!(opt_rows.len(), 1);
    assert!(opt_rows[0][1].is_none());

    // Even with all-blank-node keys, SSRF/allowlist policy still refuses blocked endpoints.
    let mut blocked = service_opts();
    blocked.outbound.allow_private = false;
    assert!(matches!(
        query(local_bnode.snapshot(), &q_bnode_inner, &blocked),
        Err(Error::NotPermitted(_))
    ));

    // 2. Multi-chunk run encountering remote blank nodes falls back to a single un-chunked
    // request so _:shared has the same blank-node identity for <urn:s/0> and <urn:s/3>.
    let local_four = store_from_nt(
        "<urn:s/0> <urn:k> 1 .\n<urn:s/1> <urn:k> 1 .\n<urn:s/2> <urn:k> 1 .\n<urn:s/3> <urn:k> 1 .\n",
    );
    let q_count_distinct = format!(
        "SELECT (COUNT(DISTINCT ?a) AS ?n) WHERE {{ ?s <urn:k> 1 . SERVICE <{}> {{ ?s <urn:addr> ?a }} }}",
        mock.url()
    );
    let mut multi_opts = service_opts();
    multi_opts.outbound.service_bulk_size = 2; // 4 keys -> 2 chunks
    let res = sorted_bag(&local_four, &q_count_distinct, &multi_opts);
    let reqs = mock.reset();
    assert_eq!(
        res,
        vec![vec![Some(
            "\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".into()
        )]],
        "shared blank node across chunks must keep identity via fallback"
    );
    assert!(
        reqs.last().is_some_and(|r| !r.query.contains("VALUES")),
        "multi-chunk blank node must trigger single un-chunked fallback"
    );

    // 3. Single-chunk run (bulk_size = 10 >= 4 keys) keeps 1 request with VALUES and
    // preserves COUNT(DISTINCT ?a) == 1 without falling back.
    let single_opts = service_opts();
    let res_single = sorted_bag(&local_four, &q_count_distinct, &single_opts);
    let reqs_single = mock.reset();
    assert_eq!(res_single, res);
    assert_eq!(reqs_single.len(), 1);
    assert!(reqs_single[0].query.contains("VALUES"));
}

/// Ineligible SERVICE algebra (OPTIONAL, UNION, MINUS, sub-select LIMIT, RAND()) and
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

    // Variable endpoint SERVICE ?ep stays on existing unsupported dispatch path.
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

/// Memory budget charging via `QueryPool` / `max_memory_bytes` refuses oversized
/// deduplication / remote result buffers cleanly, even under `SERVICE SILENT`.
#[test]
fn memory_budget_refuses_oversized_bound_service_even_when_silent() {
    let mut remote_nt = String::new();
    let mut local_nt = String::new();
    let big = "x".repeat(4096);
    for i in 0..80 {
        local_nt.push_str(&format!("<urn:big/{i}/{big}> <urn:k> 1 .\n"));
        remote_nt.push_str(&format!("<urn:big/{i}/{big}> <urn:v> \"{big}\" .\n"));
    }
    let remote_store = store_from_nt(&remote_nt);
    let local_store = store_from_nt(&local_nt);
    let mock = MockServiceHandler::start(remote_store);

    let pool = QueryPool::new(64 * 1024);
    let mut opts = service_opts();
    opts.pool = Some(pool);
    opts.max_memory_bytes = Some(64 * 1024);

    let q_silent = format!(
        "SELECT ?s ?v WHERE {{ ?s <urn:k> 1 . SERVICE SILENT <{}> {{ ?s <urn:v> ?v }} }}",
        mock.url()
    );
    let err = match query(local_store.snapshot(), &q_silent, &opts) {
        Ok(_) => panic!("expected Memory BudgetExceeded"),
        Err(e) => e,
    };
    assert!(
        matches!(
            err,
            Error::BudgetExceeded(ref b) if b.kind == BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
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
