//! In-process tests of request ids, the access log, metrics, readiness and budgets.

use super::router;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use serde_json::Value as J;
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::obs::Phase;
use sparkles_runtime::state::tests::HookPoint;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

/// 9 default-graph triples, 2 in `ex:g1`.
const DATA: &str = r#"
@prefix ex: <http://example.org/> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

ex:Student rdfs:subClassOf ex:Person .
ex:worksFor rdfs:domain ex:Employee .
ex:alice a ex:Student ; foaf:name "Alice" ; foaf:age 30 .
ex:bob a ex:Person ; foaf:name "Bob" ; foaf:age 200 .
ex:carol ex:worksFor ex:acme .

GRAPH ex:g1 {
  ex:dave a ex:Person ; foaf:age "unknown" .
}
"#;

const ALL: &str = "/ds/sparql?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D";

struct Server {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

fn server() -> Server {
    server_with(|_| {})
}

/// A ready server with dataset `ds`; `configure` sets limits and flags first.
fn server_with(configure: impl FnOnce(&mut AppState)) -> Server {
    server_with_options(StoreOptions::default(), configure)
}

fn server_with_options(opts: StoreOptions, configure: impl FnOnce(&mut AppState)) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap();
    configure(&mut state);
    let state = Arc::new(state);
    let ds = state.attach("ds", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    state.set_phase(Phase::Ready);
    let app = router(state.clone());
    Server {
        _dir: dir,
        state,
        app,
    }
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        headers,
        body,
    }
}

#[tokio::test]
async fn recreate_source_during_rename_cleanup_conflicts_before_publication() {
    let s = server();
    let original = s.state.create("a", DbType::Mem).unwrap().store.dataset_id();
    let (paused, at_cleanup) = std::sync::mpsc::channel();
    let (resume, release) = std::sync::mpsc::channel();
    s.state
        .lifecycle_hooks
        .set(HookPoint::RenameCleanup, "a", move || {
            paused.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(15)).unwrap();
        });
    let renaming = {
        let st = s.state.clone();
        std::thread::spawn(move || st.rename("a", "b").unwrap())
    };
    at_cleanup.recv_timeout(Duration::from_secs(10)).unwrap();

    assert_eq!(s.state.catalog.get("b").unwrap().dataset_id(), original);
    let create = || {
        Request::post("/$/datasets")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"dbName":"a","dbType":"persistent"}"#))
            .unwrap()
    };
    let conflict = send(&s.app, create()).await;
    let reservation_conflict = s.state.reserve("a", "reserve-test").is_err();
    let published = s.state.catalog.get("a").is_some();
    let directory_created = s.state.data_dir.join("databases/a").exists();
    resume.send(()).unwrap();
    renaming.join().unwrap();

    assert_eq!(conflict.status, StatusCode::CONFLICT, "{}", conflict.text());
    assert!(reservation_conflict);
    assert!(!published);
    assert!(!directory_created);
    drop(s.state.reserve("a", "reserve-test").unwrap());
    let recreated = send(&s.app, create()).await;
    assert_eq!(
        recreated.status,
        StatusCode::CREATED,
        "{}",
        recreated.text()
    );
    let id = s.state.get("a").unwrap().store.dataset_id();
    assert_ne!(id, original);
    assert_eq!(recreated.json()["id"], id.to_string());
}

#[tokio::test]
async fn persistent_rename_recovery_moves_request_metrics_before_source_reuse() {
    let s = server_with(|st| st.metrics = sparkles_runtime::obs::Metrics::new(true, 3));
    let original = {
        let a = s.state.create("a", DbType::Persistent).unwrap();
        a.dataset
            .update("INSERT DATA { <urn:original> <urn:p> 1 }")
            .unwrap();
        a.store.dataset_id()
    };
    let query =
        |name| format!("/{name}/sparql?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D");
    let series = |name| format!(r#"sparkles_rows_produced_total{{dataset="{name}"}}"#);
    let peaks = |name| format!(r#"sparkles_query_memory_peak_bytes_count{{dataset="{name}"}}"#);
    assert_eq!(get(&s.app, &query("a")).await.status, StatusCode::OK);
    let before = metrics_once(&s.app, &peaks("a"), 1.0).await;
    let original_rows = sample(&before, &series("a")).unwrap();
    assert!(original_rows > 0.0);

    sparkles::Catalog::fail_next_rename_registry_sync();
    let error = s.state.rename("a", "b").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected rename registry sync failure")
    );
    assert!(s.state.get("a").is_none());
    assert_eq!(s.state.get("b").unwrap().store.dataset_id(), original);

    let recovered = metrics(&s.app).await;
    assert_eq!(sample(&recovered, &series("b")), Some(original_rows));
    assert_eq!(sample(&recovered, &peaks("b")), Some(1.0));
    assert_eq!(sample(&recovered, &series("a")), None);
    assert_eq!(get(&s.app, &query("b")).await.status, StatusCode::OK);
    let queried = metrics_once(&s.app, &peaks("b"), 2.0).await;
    let destination_rows = sample(&queried, &series("b")).unwrap();
    assert!(destination_rows > original_rows);

    {
        let recreated = s.state.create("a", DbType::Persistent).unwrap();
        assert_ne!(recreated.store.dataset_id(), original);
        recreated
            .dataset
            .update("INSERT DATA { <urn:fresh> <urn:p> 2 }")
            .unwrap();
    }
    let fresh = metrics(&s.app).await;
    assert_eq!(sample(&fresh, &series("a")), Some(0.0));
    assert_eq!(sample(&fresh, &peaks("a")), None);
    assert_eq!(get(&s.app, &query("a")).await.status, StatusCode::OK);
    let after = metrics_once(&s.app, &peaks("a"), 1.0).await;
    assert!(sample(&after, &series("a")).unwrap() > 0.0);
    assert_eq!(sample(&after, &series("b")), Some(destination_rows));
    assert_eq!(sample(&after, &peaks("b")), Some(2.0));
}

#[tokio::test]
async fn persistent_rename_with_detached_destination_clears_source_request_metrics() {
    let s = server_with(|st| st.metrics = sparkles_runtime::obs::Metrics::new(true, 3));
    let original = {
        let a = s.state.create("a", DbType::Persistent).unwrap();
        a.dataset
            .update("INSERT DATA { <urn:original> <urn:p> 1 }")
            .unwrap();
        a.store.dataset_id()
    };
    let query = "/a/sparql?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D";
    let rows = r#"sparkles_rows_produced_total{dataset="a"}"#;
    let peaks = r#"sparkles_query_memory_peak_bytes_count{dataset="a"}"#;
    assert_eq!(get(&s.app, query).await.status, StatusCode::OK);
    let before = metrics_once(&s.app, peaks, 1.0).await;
    assert!(sample(&before, rows).unwrap() > 0.0);

    sparkles::Catalog::fail_next_rename_registry_sync();
    sparkles::Catalog::fail_next_rename_recovery_reopen();
    let error = s.state.rename("a", "b").unwrap_err().to_string();
    assert!(
        error.contains("injected rename registry sync failure"),
        "{error}"
    );
    assert!(
        error.contains("reopening the dataset failed too"),
        "{error}"
    );
    assert_eq!(s.state.catalog.closed(), ["b"]);
    assert!(s.state.get("b").is_none());

    let recreated = s.state.create("a", DbType::Persistent).unwrap();
    assert_ne!(recreated.store.dataset_id(), original);
    let fresh = metrics(&s.app).await;
    assert_eq!(
        (sample(&fresh, rows), sample(&fresh, peaks)),
        (Some(0.0), None)
    );
}

async fn get(app: &Router, uri: &str) -> Resp {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn get_with(app: &Router, uri: &str, name: &str, value: &str) -> Resp {
    send(
        app,
        Request::get(uri)
            .header(name, value)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

async fn metrics(app: &Router) -> String {
    let r = get(app, "/$/metrics").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.text()
}

/// The value of the sample with exactly this name and label set.
fn sample(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' '))
        .map(|v| v.parse().unwrap())
}

/// The metrics once `series` reads `want`, for a report that a request's producer
/// thread makes when it notices that the body is gone. Returns a fresh scrape once
/// `series` reaches `want` so earlier metric families rendered in the same lock-free
/// scrape pass cannot precede the `Metrics::record` call that updated `series`. Fails
/// after ten seconds.
async fn metrics_once(app: &Router, series: &str, want: f64) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let m = metrics(app).await;
        if sample(&m, series) == Some(want) {
            return metrics(app).await;
        }
        assert!(std::time::Instant::now() < deadline, "{series}: {m}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

fn is_generated_id(id: &str) -> bool {
    let b = id.as_bytes();
    id.len() == 21
        && b[8] == b'-'
        && id
            .chars()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

// ------------------------------------------------------------------ request ids ------

#[tokio::test]
async fn request_ids_are_echoed_or_generated() {
    let s = server();
    let r = get_with(&s.app, "/$/ping", "x-request-id", "abc-123").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("x-request-id"), "abc-123");

    let long = "a".repeat(129);
    for bad in ["has space", long.as_str()] {
        let r = get_with(&s.app, "/$/ping", "x-request-id", bad).await;
        let id = r.header("x-request-id");
        assert!(is_generated_id(&id), "{id}");
    }
    let (a, b) = (
        get(&s.app, "/$/ping").await.header("x-request-id"),
        get(&s.app, "/$/ping").await.header("x-request-id"),
    );
    assert!(is_generated_id(&a) && is_generated_id(&b));
    assert!(a[9..] < b[9..], "{a} then {b}");

    // errors and unknown routes carry an id too; CORS exposes it
    for uri in [
        "/nope/sparql?query=ASK%7B%7D",
        "/$/no-such-route",
        "/ds/sparql?query=SELEKT",
    ] {
        let r = get(&s.app, uri).await;
        assert!(r.status.is_client_error(), "{uri}: {}", r.status);
        assert!(!r.header("x-request-id").is_empty(), "{uri}");
    }
    let r = get_with(&s.app, "/$/ping", "origin", "http://example.com").await;
    assert!(
        r.header("access-control-expose-headers")
            .contains("x-request-id"),
        "{:?}",
        r.headers
    );
}

// ---------------------------------------------------------------------- metrics ------

#[tokio::test]
async fn metrics_count_requests_by_dataset_operation_and_outcome() {
    let s = server();
    assert_eq!(get(&s.app, ALL).await.status, StatusCode::OK);
    assert_eq!(
        get(&s.app, "/ds/sparql?query=SELEKT").await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&s.app, "/nope/sparql?query=ASK%7B%7D").await.status,
        StatusCode::NOT_FOUND
    );
    let r = get(&s.app, "/$/metrics").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.header("content-type")
            .starts_with("text/plain; version=0.0.4"),
        "{}",
        r.header("content-type")
    );
    assert_eq!(r.header("cache-control"), "no-store");
    let m = r.text();
    for (series, v) in [
        (
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#,
            1.0,
        ),
        (
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="client_error"}"#,
            1.0,
        ),
        (
            r#"sparkles_requests_total{dataset="$none",operation="query",outcome="client_error"}"#,
            1.0,
        ),
        (
            r#"sparkles_request_duration_seconds_count{dataset="ds",operation="query"}"#,
            2.0,
        ),
        (r#"sparkles_result_rows_total{dataset="ds"}"#, 9.0),
        (r#"sparkles_dataset_quads{dataset="ds"}"#, 11.0),
        ("sparkles_ready", 1.0),
    ] {
        assert_eq!(sample(&m, series), Some(v), "{series}\n{m}");
    }
    assert!(
        sample(
            &m,
            r#"sparkles_response_bytes_total{dataset="ds",operation="query"}"#
        )
        .unwrap()
            > 100.0
    );
    // nothing from the requests themselves leaks into labels
    for leak in ["nope", "SELEKT", "?s"] {
        assert!(!m.contains(leak), "{leak}\n{m}");
    }
    assert!(m.ends_with('\n'));
    // one TYPE line per family, before its samples
    let mut types = std::collections::HashSet::new();
    for l in m.lines() {
        if let Some(t) = l.strip_prefix("# TYPE ") {
            let name = t.split(' ').next().unwrap();
            assert!(types.insert(name.to_string()), "duplicate TYPE {name}");
        } else if !l.starts_with('#') {
            let name = l.split(['{', ' ']).next().unwrap();
            let family = ["_bucket", "_sum", "_count"]
                .iter()
                .find_map(|s| name.strip_suffix(s).filter(|f| types.contains(*f)))
                .unwrap_or(name);
            assert!(types.contains(family), "sample before its TYPE: {l}");
        }
    }
    // every histogram's +Inf bucket equals its count
    for l in m.lines().filter(|l| l.contains("le=\"+Inf\"")) {
        let (series, v) = l.rsplit_once(' ').unwrap();
        let count = series
            .replace("_bucket{", "_count{")
            .replace(",le=\"+Inf\"", "")
            .replace("{le=\"+Inf\"}", "");
        assert_eq!(sample(&m, &count), Some(v.parse().unwrap()), "{l}");
    }
}

async fn metrics_json_resp(app: &Router) -> J {
    let r = get(app, "/$/metrics?format=json").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()
}

/// Assert that the JSON snapshot agrees with Prometheus text on every Phase 2 series
/// (`rows_produced`, `query_memory_peak`, `rebuilds`, `rebuild_duration`) for `label`.
fn assert_prom_json_phase2_parity(prom: &str, json: &J, label: &str) {
    let mem_bounds: Vec<u64> = json["queryMemoryPeakBucketBounds"]
        .as_array()
        .expect("queryMemoryPeakBucketBounds")
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    assert_eq!(mem_bounds, sparkles_runtime::obs::MEMORY_BUCKETS);

    let rebuild_bounds: Vec<f64> = json["rebuildDurationBucketBounds"]
        .as_array()
        .expect("rebuildDurationBucketBounds")
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(rebuild_bounds, sparkles::store::REBUILD_BUCKETS);

    let ds = json["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == label)
        .unwrap_or_else(|| panic!("dataset {label} missing from JSON snapshot: {json}"));

    // rows_produced
    let rows_produced = ds["rowsProduced"].as_u64().expect("rowsProduced");
    assert_eq!(
        sample(
            prom,
            &format!(r#"sparkles_rows_produced_total{{dataset="{label}"}}"#)
        ),
        Some(rows_produced as f64),
        "rows_produced mismatch for {label}\n{prom}\n{ds}"
    );

    // query_memory_peak
    if ds["queryMemoryPeak"].is_null() {
        assert!(
            !prom.contains(&format!(
                r#"sparkles_query_memory_peak_bytes_count{{dataset="{label}"}}"#
            )),
            "unexpected query_memory_peak series in Prometheus for {label}\n{prom}"
        );
    } else {
        let peak = &ds["queryMemoryPeak"];
        let count = peak["count"].as_u64().unwrap();
        let sum = peak["sumBytes"].as_u64().unwrap();
        let buckets: Vec<u64> = peak["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap())
            .collect();
        assert_eq!(buckets.len(), mem_bounds.len() + 1);
        assert_eq!(*buckets.last().unwrap(), count);
        assert_eq!(
            sample(
                prom,
                &format!(r#"sparkles_query_memory_peak_bytes_count{{dataset="{label}"}}"#)
            ),
            Some(count as f64),
            "query_memory_peak count mismatch for {label}"
        );
        assert_eq!(
            sample(
                prom,
                &format!(r#"sparkles_query_memory_peak_bytes_sum{{dataset="{label}"}}"#)
            ),
            Some(sum as f64),
            "query_memory_peak sum mismatch for {label}"
        );
        for (i, b) in buckets.iter().enumerate() {
            let le = mem_bounds
                .get(i)
                .map_or("+Inf".to_string(), |v| v.to_string());
            assert_eq!(
                sample(
                    prom,
                    &format!(
                        r#"sparkles_query_memory_peak_bytes_bucket{{dataset="{label}",le="{le}"}}"#
                    )
                ),
                Some(*b as f64),
                "query_memory_peak bucket le={le} mismatch for {label}"
            );
        }
    }

    // rebuilds + rebuild_duration by reason
    let rebuilds = ds["rebuilds"].as_object().expect("rebuilds object");
    assert_eq!(rebuilds.len(), 2);
    for reason in sparkles::store::RebuildReason::ALL {
        let r = reason.as_str();
        let entry = &rebuilds[r];
        let count = entry["count"].as_u64().unwrap();
        assert_eq!(
            sample(
                prom,
                &format!(r#"sparkles_rebuilds_total{{dataset="{label}",reason="{r}"}}"#)
            ),
            Some(count as f64),
            "rebuilds_total mismatch for {label}/{r}"
        );
        if count == 0 {
            assert!(
                entry["duration"].is_null(),
                "zero rebuilds must have null duration for {label}/{r}: {entry}"
            );
            assert!(
                !prom.contains(&format!(
                    r#"sparkles_rebuild_duration_seconds_count{{dataset="{label}",reason="{r}"}}"#
                )),
                "unexpected rebuild_duration in Prometheus for {label}/{r}\n{prom}"
            );
        } else {
            let dur = &entry["duration"];
            let dcount = dur["count"].as_u64().unwrap();
            let dsum = dur["sumSeconds"].as_f64().unwrap();
            let buckets: Vec<u64> = dur["buckets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap())
                .collect();
            assert_eq!(dcount, count);
            assert_eq!(buckets.len(), rebuild_bounds.len() + 1);
            assert_eq!(*buckets.last().unwrap(), dcount);
            assert_eq!(
                sample(
                    prom,
                    &format!(
                        r#"sparkles_rebuild_duration_seconds_count{{dataset="{label}",reason="{r}"}}"#
                    )
                ),
                Some(dcount as f64),
                "rebuild_duration count mismatch for {label}/{r}"
            );
            let psum = sample(
                prom,
                &format!(
                    r#"sparkles_rebuild_duration_seconds_sum{{dataset="{label}",reason="{r}"}}"#
                ),
            )
            .unwrap();
            assert!(
                (psum - dsum).abs() <= 1e-9,
                "rebuild_duration sum mismatch for {label}/{r}: prom={psum} json={dsum}"
            );
            for (i, b) in buckets.iter().enumerate() {
                let le = rebuild_bounds
                    .get(i)
                    .map_or("+Inf".to_string(), |v| v.to_string());
                assert_eq!(
                    sample(
                        prom,
                        &format!(
                            r#"sparkles_rebuild_duration_seconds_bucket{{dataset="{label}",reason="{r}",le="{le}"}}"#
                        )
                    ),
                    Some(*b as f64),
                    "rebuild_duration bucket le={le} mismatch for {label}/{r}"
                );
            }
        }
    }
}

#[tokio::test]
async fn metrics_count_work_memory_peaks_and_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(
            dir.path(),
            StoreOptions {
                bulk_threshold: 1,
                ..Default::default()
            },
            Duration::from_secs(30),
        )
        .unwrap(),
    );
    let ds = state.attach("ds", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    // Also attach an untouched empty dataset with zero rebuilds and zero queries.
    state.attach("empty", DbType::Mem, None).unwrap();
    state.set_phase(Phase::Ready);
    let s = Server {
        _dir: dir,
        app: router(state.clone()),
        state,
    };

    // the fixture's load into an empty dataset was a bulk commit
    let m = metrics(&s.app).await;
    let j = metrics_json_resp(&s.app).await;
    for (series, v) in [
        (
            r#"sparkles_rebuilds_total{dataset="ds",reason="bulk"}"#,
            1.0,
        ),
        (
            r#"sparkles_rebuilds_total{dataset="ds",reason="compact"}"#,
            0.0,
        ),
        (
            r#"sparkles_rebuild_duration_seconds_count{dataset="ds",reason="bulk"}"#,
            1.0,
        ),
        (r#"sparkles_rows_produced_total{dataset="ds"}"#, 0.0),
    ] {
        assert_eq!(sample(&m, series), Some(v), "{series}\n{m}");
    }
    // a histogram has series once it has observations
    assert!(
        !m.contains(r#"sparkles_rebuild_duration_seconds_count{dataset="ds",reason="compact"}"#)
    );
    assert!(!m.contains("sparkles_query_memory_peak_bytes_count"), "{m}");
    assert_prom_json_phase2_parity(&m, &j, "ds");
    assert_prom_json_phase2_parity(&m, &j, "empty");

    let empty_ds = j["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "empty")
        .unwrap();
    assert_eq!(empty_ds["rowsProduced"], 0);
    assert!(empty_ds["queryMemoryPeak"].is_null());
    assert_eq!(empty_ds["rebuilds"]["compact"]["count"], 0);
    assert!(empty_ds["rebuilds"]["compact"]["duration"].is_null());
    assert_eq!(empty_ds["rebuilds"]["bulk"]["count"], 0);
    assert!(empty_ds["rebuilds"]["bulk"]["duration"].is_null());

    assert_eq!(get(&s.app, ALL).await.status, StatusCode::OK);
    let rq = Request::post("/ds/update")
        .header(header::CONTENT_TYPE, "application/sparql-update")
        .body(Body::from(
            "DELETE { ?s <http://xmlns.com/foaf/0.1/age> ?a } \
             WHERE { ?s <http://xmlns.com/foaf/0.1/age> ?a FILTER(?a > 100) }",
        ))
        .unwrap();
    assert_eq!(send(&s.app, rq).await.status, StatusCode::OK);

    // Failed bulk load, dry-run bulk load, and cancelled compaction publish nothing and
    // must not increment rebuild counters or histograms in either format.
    let ds = s.state.datasets()["ds"].clone();
    assert!(
        ds.store
            .load(&[Source::from_bytes(
                b"not valid ntriples".to_vec(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .is_err()
    );
    let bulk_nt: String = (0..30)
        .map(|i| format!("<http://example.org/b{i}> <http://example.org/p> \"{i}\" .\n"))
        .collect();
    let dry = sparkles::guard::WriteOptions {
        dry_run: Some(sparkles::preview::DryRun::default()),
        ..Default::default()
    };
    assert!(matches!(
        ds.store.load_with(
            &[Source::from_bytes(
                bulk_nt.as_bytes().to_vec(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )],
            sparkles::commit::CommitKind::Load,
            &dry,
        ),
        Err(sparkles::Error::DryRun(_))
    ));
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    assert!(matches!(
        ds.store.compact_with(&sparkles::store::CompactOptions {
            cancel: Some(cancel),
            ..Default::default()
        }),
        Err(sparkles::Error::Cancelled)
    ));
    let m_after_failed = metrics(&s.app).await;
    let j_after_failed = metrics_json_resp(&s.app).await;
    assert_eq!(
        sample(
            &m_after_failed,
            r#"sparkles_rebuilds_total{dataset="ds",reason="bulk"}"#
        ),
        Some(1.0)
    );
    assert_eq!(
        sample(
            &m_after_failed,
            r#"sparkles_rebuilds_total{dataset="ds",reason="compact"}"#
        ),
        Some(0.0)
    );
    assert_prom_json_phase2_parity(&m_after_failed, &j_after_failed, "ds");

    // Successful compaction and a second bulk publication.
    ds.store.compact().unwrap();
    ds.store
        .load(&[Source::from_bytes(
            bulk_nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let m = metrics(&s.app).await;
    let j = metrics_json_resp(&s.app).await;
    // the query's 9 rows at least, and the rows of the update's WHERE
    let produced = sample(&m, r#"sparkles_rows_produced_total{dataset="ds"}"#).unwrap();
    assert!(produced >= 11.0, "{m}");
    for (series, v) in [
        (
            r#"sparkles_query_memory_peak_bytes_count{dataset="ds"}"#,
            1.0,
        ),
        // a small query's estimate is under 1 MiB
        (
            r#"sparkles_query_memory_peak_bytes_bucket{dataset="ds",le="1048576"}"#,
            1.0,
        ),
        (
            r#"sparkles_rebuilds_total{dataset="ds",reason="compact"}"#,
            1.0,
        ),
        (
            r#"sparkles_rebuild_duration_seconds_bucket{dataset="ds",reason="compact",le="+Inf"}"#,
            1.0,
        ),
        (
            r#"sparkles_rebuilds_total{dataset="ds",reason="bulk"}"#,
            2.0,
        ),
        (
            r#"sparkles_rebuild_duration_seconds_bucket{dataset="ds",reason="bulk",le="+Inf"}"#,
            2.0,
        ),
    ] {
        assert_eq!(sample(&m, series), Some(v), "{series}\n{m}");
    }
    let sum = sample(
        &m,
        r#"sparkles_rebuild_duration_seconds_sum{dataset="ds",reason="compact"}"#,
    );
    assert!(sum.unwrap() > 0.0, "{m}");
    assert_prom_json_phase2_parity(&m, &j, "ds");
    assert_prom_json_phase2_parity(&m, &j, "empty");
}

#[tokio::test]
async fn metrics_parity_dataset_cap_reset_reopen_and_auth() {
    // 1. Dataset-label cap (`--metrics-max-datasets=1`): overflow datasets aggregate into `$other`.
    let s = server_with_options(
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
        |st| st.metrics = sparkles_runtime::obs::Metrics::new(true, 1),
    );
    // Trigger `ds` first so it claims the 1 named slot.
    assert_eq!(get(&s.app, ALL).await.status, StatusCode::OK);
    for extra in ["extra1", "extra2"] {
        let d = s.state.attach(extra, DbType::Mem, None).unwrap();
        d.store
            .load(&[Source::from_bytes(
                DATA.as_bytes().to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        d.store.compact().unwrap();
        assert_eq!(
            get(
                &s.app,
                &format!("/{extra}/sparql?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D")
            )
            .await
            .status,
            StatusCode::OK
        );
    }
    let m = metrics(&s.app).await;
    let j = metrics_json_resp(&s.app).await;
    assert!(!m.contains("extra1") && !m.contains("extra2"), "{m}");
    assert!(
        !j["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "extra1" || d["name"] == "extra2"),
        "{j}"
    );
    assert_prom_json_phase2_parity(&m, &j, "ds");
    assert_prom_json_phase2_parity(&m, &j, "$other");
    let other = j["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "$other")
        .unwrap();
    assert_eq!(other["queryMemoryPeak"]["count"], 2);
    assert_eq!(other["rebuilds"]["bulk"]["count"], 2);
    assert_eq!(other["rebuilds"]["compact"]["count"], 2);

    // Deleting one overflow dataset must keep `$other` counters and rebuilds monotonic.
    assert!(s.state.delete("extra1").unwrap());
    let m = metrics(&s.app).await;
    let j = metrics_json_resp(&s.app).await;
    assert_prom_json_phase2_parity(&m, &j, "ds");
    assert_prom_json_phase2_parity(&m, &j, "$other");
    let other = j["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "$other")
        .unwrap();
    assert_eq!(other["queryMemoryPeak"]["count"], 2);
    assert_eq!(other["rebuilds"]["bulk"]["count"], 2);
    assert_eq!(other["rebuilds"]["compact"]["count"], 2);

    // Deleting the final overflow dataset keeps `$other` in both Prometheus and JSON
    // with zero live quads and preserved monotonic counters/rebuilds.
    assert!(s.state.delete("extra2").unwrap());
    let m = metrics(&s.app).await;
    let j = metrics_json_resp(&s.app).await;
    assert_prom_json_phase2_parity(&m, &j, "ds");
    assert_prom_json_phase2_parity(&m, &j, "$other");
    let other = j["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "$other")
        .unwrap();
    assert_eq!(other["quads"], 0);
    assert_eq!(other["queryMemoryPeak"]["count"], 2);
    assert_eq!(other["rebuilds"]["bulk"]["count"], 2);
    assert_eq!(other["rebuilds"]["compact"]["count"], 2);

    // Adding a new overflow dataset continues `$other` monotonically.
    {
        let d = s.state.attach("extra3", DbType::Mem, None).unwrap();
        d.store
            .load(&[Source::from_bytes(
                DATA.as_bytes().to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        d.store.compact().unwrap();
    }
    assert_eq!(
        get(
            &s.app,
            "/extra3/sparql?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D"
        )
        .await
        .status,
        StatusCode::OK
    );
    let m = metrics(&s.app).await;
    let j = metrics_json_resp(&s.app).await;
    assert_prom_json_phase2_parity(&m, &j, "ds");
    assert_prom_json_phase2_parity(&m, &j, "$other");
    let other = j["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "$other")
        .unwrap();
    assert_eq!(other["queryMemoryPeak"]["count"], 3);
    assert_eq!(other["rebuilds"]["bulk"]["count"], 3);
    assert_eq!(other["rebuilds"]["compact"]["count"], 3);

    // Deleting the named slot (`ds`) promotes `extra3` cleanly to its own named slot
    // while retiring `extra3`'s earlier rebuilds into `$other` without double counting.
    assert!(s.state.delete("ds").unwrap());
    let m = metrics(&s.app).await;
    let j = metrics_json_resp(&s.app).await;
    assert!(!m.contains(r#"dataset="ds""#), "{m}");
    assert_prom_json_phase2_parity(&m, &j, "extra3");
    assert_prom_json_phase2_parity(&m, &j, "$other");
    let promoted = j["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "extra3")
        .unwrap();
    assert_eq!(promoted["rowsProduced"], 0);
    assert_eq!(promoted["rebuilds"]["bulk"]["count"], 0);
    assert_eq!(promoted["rebuilds"]["compact"]["count"], 0);
    let other = j["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "$other")
        .unwrap();
    assert_eq!(other["rebuilds"]["bulk"]["count"], 3);
    assert_eq!(other["rebuilds"]["compact"]["count"], 3);

    // 2. Rename preserves Phase 2 counters and histograms, then delete/recreate resets them.
    let s = server();
    let create = Request::post("/$/datasets")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"dbName":"tmp","dbType":"mem"}"#))
        .unwrap();
    assert_eq!(send(&s.app, create).await.status, StatusCode::CREATED);
    {
        let tmp = s.state.get("tmp").unwrap();
        tmp.store
            .load(&[Source::from_bytes(
                DATA.as_bytes().to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        tmp.store.compact().unwrap();
    }
    assert_eq!(
        get(
            &s.app,
            "/tmp/sparql?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D"
        )
        .await
        .status,
        StatusCode::OK
    );
    let m_before = metrics(&s.app).await;
    let j_before = metrics_json_resp(&s.app).await;
    assert_prom_json_phase2_parity(&m_before, &j_before, "tmp");
    let tmp_before = j_before["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "tmp")
        .unwrap()
        .clone();
    s.state.rename("tmp", "tmp_renamed").unwrap();
    let m_renamed = metrics(&s.app).await;
    let j_renamed = metrics_json_resp(&s.app).await;
    assert!(!m_renamed.contains(r#"dataset="tmp""#), "{m_renamed}");
    assert!(
        !j_renamed["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "tmp"),
        "{j_renamed}"
    );
    assert_prom_json_phase2_parity(&m_renamed, &j_renamed, "tmp_renamed");
    let renamed_ds = j_renamed["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "tmp_renamed")
        .unwrap();
    assert_eq!(renamed_ds["rowsProduced"], tmp_before["rowsProduced"]);
    assert_eq!(renamed_ds["queryMemoryPeak"], tmp_before["queryMemoryPeak"]);
    assert_eq!(renamed_ds["rebuilds"], tmp_before["rebuilds"]);

    let del = Request::delete("/$/datasets/tmp_renamed")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&s.app, del).await.status, StatusCode::OK);
    let m_del = metrics(&s.app).await;
    let j_del = metrics_json_resp(&s.app).await;
    assert!(!m_del.contains(r#"dataset="tmp_renamed""#), "{m_del}");
    assert!(
        !j_del["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"] == "tmp_renamed"),
        "{j_del}"
    );
    let create = Request::post("/$/datasets")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"dbName":"tmp_renamed","dbType":"mem"}"#))
        .unwrap();
    assert_eq!(send(&s.app, create).await.status, StatusCode::CREATED);
    let m_new = metrics(&s.app).await;
    let j_new = metrics_json_resp(&s.app).await;
    assert_prom_json_phase2_parity(&m_new, &j_new, "tmp_renamed");
    let new_ds = j_new["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "tmp_renamed")
        .unwrap();
    assert_eq!(new_ds["rowsProduced"], 0);
    assert!(new_ds["queryMemoryPeak"].is_null());
    assert_eq!(new_ds["rebuilds"]["compact"]["count"], 0);
    assert!(new_ds["rebuilds"]["compact"]["duration"].is_null());
    assert_eq!(new_ds["rebuilds"]["bulk"]["count"], 0);
    assert!(new_ds["rebuilds"]["bulk"]["duration"].is_null());

    // 3. Reopening a persistent dataset resets rebuild counts and durations to zero.
    let dir = tempfile::tempdir().unwrap();
    {
        let st = Arc::new(
            AppState::new(
                dir.path(),
                StoreOptions {
                    bulk_threshold: 0,
                    ..Default::default()
                },
                Duration::from_secs(30),
            )
            .unwrap(),
        );
        let d = st.create("disk", DbType::Persistent).unwrap();
        d.store
            .load(&[Source::from_bytes(
                DATA.as_bytes().to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        d.store.compact().unwrap();
        st.set_phase(Phase::Ready);
        let app = router(st);
        let m = metrics(&app).await;
        let j = metrics_json_resp(&app).await;
        assert_prom_json_phase2_parity(&m, &j, "disk");
        let disk = j["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "disk")
            .unwrap();
        assert_eq!(disk["rebuilds"]["bulk"]["count"], 1);
        assert_eq!(disk["rebuilds"]["compact"]["count"], 1);
    }
    {
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st.set_phase(Phase::Ready);
        let app = router(st);
        let m = metrics(&app).await;
        let j = metrics_json_resp(&app).await;
        assert_prom_json_phase2_parity(&m, &j, "disk");
        let disk = j["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "disk")
            .unwrap();
        assert_eq!(disk["quads"], 11);
        assert_eq!(disk["rowsProduced"], 0);
        assert!(disk["queryMemoryPeak"].is_null());
        assert_eq!(disk["rebuilds"]["bulk"]["count"], 0);
        assert!(disk["rebuilds"]["bulk"]["duration"].is_null());
        assert_eq!(disk["rebuilds"]["compact"]["count"], 0);
        assert!(disk["rebuilds"]["compact"]["duration"].is_null());
    }

    // 3b. Persistent overflow rename conserves `$other` rebuilds, promoted persistent
    //     rename drops stale `promoted_offset`, and unscraped named-eligible delete does
    //     not leak into `$other`.
    {
        let dir = tempfile::tempdir().unwrap();
        let mut st = AppState::new(
            dir.path(),
            StoreOptions {
                bulk_threshold: 1,
                ..Default::default()
            },
            Duration::from_secs(30),
        )
        .unwrap();
        st.metrics = sparkles_runtime::obs::Metrics::new(true, 1);
        let st = Arc::new(st);
        st.create("a", DbType::Mem).unwrap();
        {
            let b = st.create("b", DbType::Persistent).unwrap();
            b.store
                .load(&[Source::from_bytes(
                    DATA.as_bytes().to_vec(),
                    oxrdfio::RdfFormat::TriG,
                    None,
                )])
                .unwrap();
        }
        st.set_phase(Phase::Ready);
        let app = router(st.clone());
        assert_eq!(
            get(&app, "/a/sparql?query=ASK%7B%7D").await.status,
            StatusCode::OK
        );
        let m1 = metrics(&app).await;
        let j1 = metrics_json_resp(&app).await;
        assert_prom_json_phase2_parity(&m1, &j1, "$other");
        // Persistent overflow rename `b -> c` keeps `$other` at 1.
        st.rename("b", "c").unwrap();
        let m2 = metrics(&app).await;
        let j2 = metrics_json_resp(&app).await;
        assert_prom_json_phase2_parity(&m2, &j2, "$other");
        let other2 = j2["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "$other")
            .unwrap();
        assert_eq!(other2["rebuilds"]["bulk"]["count"], 1);
        // Promote `c` after deleting `a`, then persistent rename `c -> d`: fresh `d`
        // reports its first post-rename rebuild as 1 without stale `promoted_offset`.
        {
            let c = st.get("c").unwrap();
            let nt: String = (0..5)
                .map(|i| format!("<http://example.org/n1_{i}> <http://example.org/p> \"{i}\" .\n"))
                .collect();
            c.store
                .load(&[Source::from_bytes(
                    nt.into_bytes(),
                    oxrdfio::RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
        }
        let _ = metrics_json_resp(&app).await;
        assert!(st.delete("a").unwrap());
        let _ = metrics_json_resp(&app).await;
        st.rename("c", "d").unwrap();
        {
            let d = st.get("d").unwrap();
            let nt: String = (0..5)
                .map(|i| format!("<http://example.org/n2_{i}> <http://example.org/p> \"{i}\" .\n"))
                .collect();
            d.store
                .load(&[Source::from_bytes(
                    nt.into_bytes(),
                    oxrdfio::RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
        }
        let m3 = metrics(&app).await;
        let j3 = metrics_json_resp(&app).await;
        assert_prom_json_phase2_parity(&m3, &j3, "d");
        let d3 = j3["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "d")
            .unwrap();
        assert_eq!(d3["rebuilds"]["bulk"]["count"], 1);
        // Delete `d` so `named = 0 < 1` while `$other` exists; unscraped `x` must not leak.
        assert!(st.delete("d").unwrap());
        let j4 = metrics_json_resp(&app).await;
        let before = j4["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "$other")
            .unwrap()["rebuilds"]["bulk"]["count"]
            .as_u64()
            .unwrap();
        {
            let x = st.create("x", DbType::Mem).unwrap();
            x.store
                .load(&[Source::from_bytes(
                    DATA.as_bytes().to_vec(),
                    oxrdfio::RdfFormat::TriG,
                    None,
                )])
                .unwrap();
        }
        assert!(st.delete("x").unwrap());
        let j5 = metrics_json_resp(&app).await;
        let after = j5["datasets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "$other")
            .unwrap()["rebuilds"]["bulk"]["count"]
            .as_u64()
            .unwrap();
        assert_eq!(after, before);
    }

    // 4. Access policy: both Prometheus and JSON require `metrics` permission and never
    //    leak unauthorized or nonexistent dataset names.
    #[cfg(feature = "auth")]
    {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let reader_pw = sparkles_runtime::auth::hash_password_with("reader-pw", 8, 1, 1).unwrap();
        let obs_pw = sparkles_runtime::auth::hash_password_with("obs-pw", 8, 1, 1).unwrap();
        let cfg_path = dir.path().join("auth.toml");
        std::fs::write(
            &cfg_path,
            format!(
                r#"
version = 1

[[users]]
name = "reader"
password = "{reader_pw}"
datasets = {{ ds = "read" }}

[[users]]
name = "observer"
password = "{obs_pw}"
server = ["metrics"]
"#
            ),
        )
        .unwrap();
        let mut st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        st.auth = Some(Arc::new(
            sparkles_runtime::auth::Auth::open(&cfg_path, dir.path())
                .unwrap()
                .0,
        ));
        let st = Arc::new(st);
        let d = st.attach("ds", DbType::Mem, None).unwrap();
        d.store
            .load(&[Source::from_bytes(
                DATA.as_bytes().to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        st.set_phase(Phase::Ready);
        let app = router(st);
        let basic = |u: &str, p: &str| {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"))
            )
        };
        for path in ["/$/metrics", "/$/metrics?format=json"] {
            assert_eq!(get(&app, path).await.status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                get_with(&app, path, "authorization", &basic("reader", "reader-pw"))
                    .await
                    .status,
                StatusCode::FORBIDDEN
            );
        }
        // Reader probes a nonexistent dataset and runs a query on `ds`.
        assert_eq!(
            get_with(
                &app,
                "/secret/sparql?query=ASK%7B%7D",
                "authorization",
                &basic("reader", "reader-pw"),
            )
            .await
            .status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get_with(&app, ALL, "authorization", &basic("reader", "reader-pw"))
                .await
                .status,
            StatusCode::OK
        );
        let auth_hdr = basic("observer", "obs-pw");
        let prom = get_with(&app, "/$/metrics", "authorization", &auth_hdr).await;
        let json_r = get_with(&app, "/$/metrics?format=json", "authorization", &auth_hdr).await;
        assert_eq!(prom.status, StatusCode::OK);
        assert_eq!(json_r.status, StatusCode::OK);
        let m = prom.text();
        let j = json_r.json();
        assert!(!m.contains("secret"), "{m}");
        assert!(!j.to_string().contains("secret"), "{j}");
        // `$none` belongs to request series only, never dataset work/memory series.
        assert!(
            m.contains(r#"sparkles_requests_total{dataset="$none""#),
            "{m}"
        );
        assert!(
            !m.contains(r#"sparkles_rows_produced_total{dataset="$none"}"#),
            "{m}"
        );
        assert!(
            !m.contains(r#"sparkles_query_memory_peak_bytes_count{dataset="$none"}"#),
            "{m}"
        );
        assert!(
            !j["datasets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["name"] == "$none"),
            "{j}"
        );
        assert_prom_json_phase2_parity(&m, &j, "ds");
    }
}

#[tokio::test]
async fn health_and_metrics_traffic_is_not_counted() {
    let s = server();
    for _ in 0..5 {
        get(&s.app, "/$/ping").await;
    }
    for _ in 0..3 {
        metrics(&s.app).await;
    }
    get(&s.app, "/$/ready").await;
    let m = metrics(&s.app).await;
    assert!(
        !m.lines()
            .any(|l| l.starts_with("sparkles_requests_total") && l.contains("operation=\"admin\"")),
        "{m}"
    );
    // other admin requests are
    get(&s.app, "/$/server").await;
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(
            &m,
            r#"sparkles_requests_total{dataset="$none",operation="admin",outcome="ok"}"#
        ),
        Some(1.0),
        "{m}"
    );
}

#[tokio::test]
async fn metrics_json_snapshot_and_disabled_metrics() {
    let s = server();
    get(&s.app, ALL).await;
    let r = get(&s.app, "/$/metrics?format=json").await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(j["formatVersion"], 1);
    assert_eq!(j["ready"], true);
    assert_eq!(j["bucketBounds"].as_array().unwrap().len(), 16);
    let q = j["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["dataset"] == "ds" && r["operation"] == "query")
        .unwrap();
    assert_eq!(q["outcomes"]["ok"], 1);
    assert_eq!(q["count"], 1);
    assert_eq!(q["buckets"].as_array().unwrap().len(), 17);
    let ds = &j["datasets"][0];
    assert_eq!(ds["name"], "ds");
    assert_eq!(ds["quads"], 11);
    assert_eq!(ds["resultRows"], 9);
    assert!(ds["blockCache"]["capacityBytes"].as_u64().unwrap() > 0);
    assert_eq!(j["limits"]["maxRows"], 200_000_000);

    let s = server_with(|st| st.metrics = sparkles_runtime::obs::Metrics::new(false, 100));
    get(&s.app, ALL).await;
    assert_eq!(
        get(&s.app, "/$/metrics").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&s.app, "/$/metrics?format=json").await.status,
        StatusCode::NOT_FOUND
    );
}

/// A Fuseki series of dataset `ds`.
fn fuseki(name: &str, endpoint: &str, operation: &str, description: &str) -> String {
    format!(
        r#"{name}{{application="fuseki",dataset="/ds",description="{description}",endpoint="{endpoint}",operation="{operation}"}}"#
    )
}

#[tokio::test]
async fn fuseki_metric_names_are_opt_in() {
    let s = server();
    get(&s.app, ALL).await;
    let m = metrics(&s.app).await;
    assert!(!m.contains("fuseki"), "{m}");

    let s = server_with(|st| st.metrics.fuseki_names = true);
    let m = metrics(&s.app).await;
    // no series before the first request, but the process gauges at once
    assert!(!m.lines().any(|l| l.starts_with("fuseki_requests")), "{m}");
    assert!(m.contains("# TYPE fuseki_requests_good gauge"), "{m}");
    assert!(sample(&m, r#"system_cpu_count{application="fuseki"}"#).unwrap() >= 1.0);
    assert!(sample(&m, r#"process_uptime_seconds{application="fuseki"}"#).is_some());
    assert!(sample(&m, r#"process_start_time_seconds{application="fuseki"}"#).unwrap() > 1e9);

    assert_eq!(get(&s.app, ALL).await.status, StatusCode::OK);
    assert_eq!(get(&s.app, ALL).await.status, StatusCode::OK);
    assert_eq!(
        get(&s.app, "/ds/sparql?query=SELEKT").await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&s.app, "/ds?query=ASK%7B%7D").await.status,
        StatusCode::OK
    );
    assert_eq!(get(&s.app, "/ds/get?default").await.status, StatusCode::OK);
    let update = Request::post("/ds/update")
        .header("content-type", "application/sparql-update")
        .body(Body::from("INSERT DATA { <urn:a> <urn:b> <urn:c> }"))
        .unwrap();
    assert_eq!(send(&s.app, update).await.status, StatusCode::OK);
    // requests that name no dataset, and routes Fuseki has no endpoint for, are left out
    get(&s.app, "/nope/sparql?query=ASK%7B%7D").await;
    get(&s.app, "/$/server").await;

    let m = metrics(&s.app).await;
    let query = |n| fuseki(n, "sparql", "query", "SPARQL Query");
    for (series, v) in [
        (query("fuseki_requests"), 3.0),
        (query("fuseki_requests_good"), 2.0),
        (query("fuseki_requests_bad"), 1.0),
        (
            fuseki("fuseki_requests_good", "", "query", "SPARQL Query"),
            1.0,
        ),
        (
            fuseki(
                "fuseki_requests_good",
                "get",
                "gsp-r",
                "Graph Store Protocol (Read)",
            ),
            1.0,
        ),
        (
            fuseki("fuseki_requests", "update", "update", "SPARQL Update"),
            1.0,
        ),
        (
            fuseki("fuseki_requests_bad", "update", "update", "SPARQL Update"),
            0.0,
        ),
    ] {
        assert_eq!(sample(&m, &series), Some(v), "{series}\n{m}");
    }
    let fuseki_lines: Vec<&str> = m
        .lines()
        .filter(|l| l.starts_with("fuseki_requests"))
        .collect();
    // three families of four endpoints, all of dataset /ds
    assert_eq!(fuseki_lines.len(), 12, "{m}");
    assert!(
        fuseki_lines.iter().all(|l| l.contains("dataset=\"/ds\"")),
        "{m}"
    );
    // the Sparkles names are still there
    assert_eq!(
        sample(
            &m,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#
        ),
        Some(3.0),
        "{m}"
    );
}

#[tokio::test]
async fn read_only_graph_store_counts_as_fuseki_gsp_r() {
    let s = server_with(|st| {
        st.metrics.fuseki_names = true;
        st.read_only = true;
    });
    assert_eq!(get(&s.app, "/ds/data?default").await.status, StatusCode::OK);
    let m = metrics(&s.app).await;
    let series = fuseki(
        "fuseki_requests_good",
        "data",
        "gsp-r",
        "Graph Store Protocol (Read)",
    );
    assert_eq!(sample(&m, &series), Some(1.0), "{m}");
}

#[tokio::test]
async fn metrics_listener_serves_only_metrics() {
    let s = server();
    get(&s.app, ALL).await;
    let app = sparkles_runtime::obs::metrics_router(s.state.clone());
    let r = get(&app, "/$/metrics").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        sample(
            &r.text(),
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#
        ),
        Some(1.0)
    );
    assert_eq!(get(&app, ALL).await.status, StatusCode::NOT_FOUND);
    assert_eq!(get(&app, "/$/ping").await.status, StatusCode::NOT_FOUND);
    // a page that rebinds its DNS name to the listener is refused, as on the main one
    let r = get_with(&app, "/$/metrics", "host", "evil.example").await;
    assert_eq!(r.status, StatusCode::MISDIRECTED_REQUEST);
    // scrapes are not counted on either listener
    let m = metrics(&s.app).await;
    assert!(
        !m.lines()
            .any(|l| l.starts_with("sparkles_requests_total") && l.contains("operation=\"admin\"")),
        "{m}"
    );
}

#[tokio::test]
async fn deleted_datasets_lose_their_series() {
    let s = server();
    let create = Request::post("/$/datasets")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"dbName":"tmp","dbType":"mem"}"#))
        .unwrap();
    assert_eq!(send(&s.app, create).await.status, StatusCode::CREATED);
    get(&s.app, "/tmp/sparql?query=ASK%7B%7D").await;
    assert!(metrics(&s.app).await.contains("dataset=\"tmp\""));
    let del = Request::delete("/$/datasets/tmp")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&s.app, del).await.status, StatusCode::OK);
    let m = metrics(&s.app).await;
    assert!(!m.contains("dataset=\"tmp\""), "{m}");
}

// -------------------------------------------------------------------- readiness ------

#[tokio::test]
async fn readiness_reports_phase_and_datasets() {
    let s = server();
    let r = get(&s.app, "/$/ready").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("cache-control"), "no-store");
    let j = r.json();
    assert_eq!(j["status"], "ready");
    assert_eq!(j["ready"], true);
    assert!(j["uptimeSeconds"].as_u64().is_some());
    assert_eq!(
        j["datasets"],
        serde_json::json!([{"name":"ds","type":"mem","state":"open","ready":true,"walBytes":0,"deltaQuads":11,"replication":{"role":"primary","ready":true}}])
    );
    assert_eq!(get(&s.app, "/$/ready/ds").await.status, StatusCode::OK);
    assert_eq!(
        get(&s.app, "/$/ready/zz").await.status,
        StatusCode::NOT_FOUND
    );

    // a persistent dataset reports its generation and write-ahead log
    let create = Request::post("/$/datasets")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"dbName":"disk","dbType":"persistent"}"#))
        .unwrap();
    assert_eq!(send(&s.app, create).await.status, StatusCode::CREATED);
    let upd = Request::post("/disk/update")
        .header(header::CONTENT_TYPE, "application/sparql-update")
        .body(Body::from("INSERT DATA { <urn:a> <urn:b> <urn:c> }"))
        .unwrap();
    assert_eq!(send(&s.app, upd).await.status, StatusCode::OK);
    let j = get(&s.app, "/$/ready/disk").await.json();
    let d = &j["datasets"][0];
    assert_eq!(d["type"], "persistent");
    assert!(d["generation"].as_str().unwrap().starts_with("gen-"));
    assert!(d["walBytes"].as_u64().unwrap() > 0, "{d}");
    assert_eq!(d["deltaQuads"], 1);

    s.state.set_phase(Phase::Draining);
    let r = get(&s.app, "/$/ready").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    let j = r.json();
    assert_eq!(
        (j["status"].as_str(), j["ready"].as_bool()),
        (Some("draining"), Some(false))
    );
    assert_eq!(sample(&metrics(&s.app).await, "sparkles_ready"), Some(0.0));
}

#[tokio::test]
async fn server_info_lists_the_limits() {
    let s = server_with(|st| st.limits.max_result_bytes = None);
    let j = get(&s.app, "/$/server").await.json();
    assert_eq!(
        j["limits"],
        serde_json::json!({
            "timeoutSeconds": 30.0,
            "updateTimeoutSeconds": 0.0,
            "maxTimeoutSeconds": 1800.0,
            "queryMemoryBytes": 8u64 << 30,
            "classifyMemoryBytes": 8u64 << 30,
            "maxOntologyTriples": 5_000_000,
            "maxResultBytes": 0,
            "maxExportBytes": 0,
            "maxRows": 200_000_000,
            "maxRowsProduced": 0,
            "maxDatasetBytes": 0,
            "maxQueryBodyBytes": 16u64 << 20,
            "maxUpdateBodyBytes": 256u64 << 20,
            "maxAdminBodyBytes": 16u64 << 20,
            "maxUploadBytes": 4u64 << 30,
        })
    );
}

#[tokio::test]
async fn updates_have_their_own_timeout() {
    let update = |uri: &str| {
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from("INSERT DATA { <urn:t> <urn:p> 1 }"))
            .unwrap()
    };
    // the query timeout does not apply to updates
    let s = server_with(|st| st.default_timeout = Duration::from_nanos(1));
    let r = send(&s.app, update("/ds/update")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // --update-timeout does, and a timed-out update changes nothing
    let s = server_with(|st| st.limits.update_timeout = Some(Duration::from_nanos(1)));
    let before = s.state.get("ds").unwrap().store.snapshot().len();
    let r = send(&s.app, update("/ds/update")).await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
    assert_eq!(s.state.get("ds").unwrap().store.snapshot().len(), before);
    // an explicit timeout= overrides it
    let r = send(&s.app, update("/ds/update?timeout=30")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

// ---------------------------------------------------------------------- budgets ------

#[tokio::test]
async fn memory_budget_fails_with_507() {
    // A one-row answer charges its result backing, variables and table, which
    // need more than 1 KiB, and its writer charges its 8 KiB output buffer and first
    // row marks (9 KiB) at its first byte, so the budget is 16 KiB, which a cross
    // product of three patterns over the test data exceeds.
    let s = server_with(|st| st.limits.query_memory_bytes = Some(16 << 10));
    let r = get(
        &s.app,
        "/ds/sparql?query=SELECT%20*%20WHERE%20%7B%3Fa%20%3Fb%20%3Fc%20.%20%3Fd%20%3Fe%20%3Ff%20.%20%3Fg%20%3Fh%20%3Fi%7D",
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    let j = r.json();
    assert!(
        j["error"]
            .as_str()
            .unwrap()
            .starts_with("query exceeds its memory budget: needs about "),
        "{j}"
    );
    assert_eq!(j["budget"], "memory");
    assert_eq!(j["limit"], 16 << 10);
    assert!(j["requested"].as_u64().unwrap() > 16 << 10);
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(
            &m,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="budget"}"#
        ),
        Some(1.0),
        "{m}"
    );
    assert_eq!(
        sample(
            &m,
            r#"sparkles_budget_exceeded_total{dataset="ds",budget="memory"}"#
        ),
        Some(1.0)
    );
    let r = get(
        &s.app,
        "/ds/sparql?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D%20LIMIT%201",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // the update WHERE clause runs under the same budget
    let upd = Request::post("/ds/update")
        .header(header::CONTENT_TYPE, "application/sparql-update")
        .body(Body::from(
            "INSERT { ?a <urn:x> ?d } WHERE { ?a ?b ?c . ?d ?e ?f . ?g ?h ?i }",
        ))
        .unwrap();
    let r = send(&s.app, upd).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["budget"], "memory");
}

async fn tsv(app: &Router, uri: &str) -> Resp {
    get_with(app, uri, "accept", "text/tab-separated-values").await
}

#[tokio::test]
async fn result_budget_fails_with_507() {
    let s = server_with(|st| st.limits.max_result_bytes = Some(200));
    let r = tsv(&s.app, ALL).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    let j = r.json();
    assert_eq!(j["budget"], "result-bytes");
    assert_eq!(j["limit"], 200);
    assert_eq!(
        j["error"],
        "response exceeds the result size budget of 200 B"
    );
    assert_eq!(
        get(&s.app, "/ds/sparql?query=ASK%20%7B%7D").await.status,
        StatusCode::OK
    );
    // the Sparkles JSON format
    let r = get_with(&s.app, ALL, "accept", "application/x-sparkles+json").await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE);
    // Graph Store GET has its own budget (unlimited by default)
    let r = get(&s.app, "/ds/data?default").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.body.len() > 200);
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(
            &m,
            r#"sparkles_budget_exceeded_total{dataset="ds",budget="result-bytes"}"#
        ),
        Some(2.0),
        "{m}"
    );
    // `send` limits what is serialized
    let r = tsv(&s.app, &format!("{ALL}&send=1")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let s = server_with(|st| st.limits.max_result_bytes = None);
    let r = tsv(&s.app, ALL).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.len() > 200);
    assert_eq!(get(&s.app, "/ds/data?default").await.status, StatusCode::OK);
}

#[tokio::test]
async fn graph_store_get_streams_large_graphs() {
    let s = server_with(|st| st.limits.max_result_bytes = None);
    let ds = s.state.get("ds").unwrap();
    // well past one 64 KiB chunk
    let nt: String = (0..5000)
        .map(|i| format!("<urn:s{i}> <urn:p> \"value number {i}\" .\n"))
        .collect();
    ds.store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let r = get_with(&s.app, "/ds/data", "accept", "application/n-quads").await;
    assert_eq!(r.status, StatusCode::OK);
    let mut got: Vec<&str> = std::str::from_utf8(&r.body).unwrap().lines().collect();
    got.sort_unstable();
    let mut dump = Vec::new();
    ds.store.dump_nquads(&mut dump).unwrap();
    let mut want: Vec<&str> = std::str::from_utf8(&dump).unwrap().lines().collect();
    want.sort_unstable();
    assert_eq!(got, want);
    assert!(r.body.len() > 128 << 10);
    // the streamed bytes are counted once the stream ends
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(
            &m,
            r#"sparkles_response_bytes_total{dataset="ds",operation="gsp"}"#
        ),
        Some(r.body.len() as f64),
        "{m}"
    );
    // through the compression layer, which polls the body again after its end
    let gz = Request::get("/ds/data")
        .header(header::ACCEPT, "application/n-quads")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(Body::empty())
        .unwrap();
    let r2 = send(&s.app, gz).await;
    assert_eq!(r2.status, StatusCode::OK);
    let mut plain = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&r2.body[..]), &mut plain)
        .unwrap();
    assert_eq!(plain, r.body);
    // HEAD has the headers and no body
    let head = Request::head("/ds/data?default")
        .body(Body::empty())
        .unwrap();
    let r = send(&s.app, head).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.is_empty());
}

#[tokio::test]
async fn large_query_results_are_streamed() {
    let s = server_with(|st| st.limits.max_result_bytes = Some(64 << 20));
    let ds = s.state.get("ds").unwrap();
    // about 3 MiB as TSV: well past the 1 MiB a response is buffered for
    let nt: String = (0..30_000)
        .map(|i| format!("<urn:big:{i}> <urn:big:p> \"{}\" .\n", "x".repeat(80)))
        .collect();
    ds.store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let q =
        "/ds/sparql?query=SELECT%20%3Fs%20%3Fo%20WHERE%20%7B%3Fs%20%3Curn%3Abig%3Ap%3E%20%3Fo%7D";
    let r = tsv(&s.app, q).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("content-length").is_empty(), "streamed");
    assert_eq!(r.text().lines().count(), 30_001);
    assert!(r.body.len() > 2 << 20);
    // the commit header is set before the body streams
    assert!(!r.header("sparkles-commit").is_empty());
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(
            &m,
            r#"sparkles_response_bytes_total{dataset="ds",operation="query"}"#
        ),
        Some(r.body.len() as f64),
        "{m}"
    );
    // a small result is still sent whole
    let r = tsv(&s.app, "/ds/sparql?query=ASK%20%7B%7D").await;
    assert_eq!(r.header("content-length"), r.body.len().to_string());
}

#[tokio::test]
async fn row_limit_keeps_507() {
    let s = server_with(|st| st.limits.max_rows = 5);
    let r = tsv(&s.app, ALL).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    let j = r.json();
    assert_eq!(
        (
            j["budget"].as_str(),
            j["limit"].as_u64(),
            j["requested"].as_u64()
        ),
        // the scan is refused at its sixth row, before the whole table is built
        (Some("rows"), Some(5), Some(6))
    );
    // and so is a streamed scan, which asks for no row past the budget
    let r = tsv(&s.app, &format!("{ALL}&execution=streaming")).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    let j = r.json();
    assert_eq!(
        (
            j["budget"].as_str(),
            j["limit"].as_u64(),
            j["requested"].as_u64()
        ),
        (Some("rows"), Some(5), Some(6))
    );
}

// ------------------------------------------------------------------- access log ------

/// Collects everything the subscriber writes.
#[derive(Clone, Default)]
struct Buf(Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buf {
    type Writer = Buf;
    fn make_writer(&'a self) -> Buf {
        self.clone()
    }
}

fn access_lines(access_log: bool) -> Vec<String> {
    access_lines_of(|| async move {
        let s = server_with(|st| st.access_log = access_log);
        let r = get_with(&s.app, ALL, "x-request-id", "t-1").await;
        assert_eq!(r.status, StatusCode::OK);
        // health checks are logged at DEBUG, below this subscriber's level
        get(&s.app, "/$/ping").await;
    })
}

/// The `sparkles::access` lines logged while `run` runs on a current-thread runtime.
fn access_lines_of<F: std::future::Future<Output = ()>>(run: impl FnOnce() -> F) -> Vec<String> {
    access_lines_with_runtime(tokio::runtime::Builder::new_current_thread(), run)
}

fn access_lines_with_runtime<F: std::future::Future<Output = ()>>(
    mut runtime: tokio::runtime::Builder,
    run: impl FnOnce() -> F,
) -> Vec<String> {
    // While a single dispatcher exists, tracing computes the interest of a callsite first
    // hit on another thread from that thread's default (none, in parallel tests) and
    // caches it for everyone; a second live dispatcher turns that shortcut off.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_current_span(true)
        .with_span_list(false)
        .with_writer(buf.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        // callsites first hit by tests running in parallel (without a subscriber) may
        // have cached that they are disabled
        tracing::callsite::rebuild_interest_cache();
        runtime.enable_all().build().unwrap().block_on(run());
    });
    let text = String::from_utf8(buf.0.lock().clone()).unwrap();
    text.lines()
        .filter(|l| l.contains(r#""target":"sparkles::access""#))
        .map(str::to_string)
        .collect()
}

#[test]
fn access_log_has_one_structured_line_per_request() {
    let lines = access_lines(true);
    assert_eq!(lines.len(), 1, "{lines:#?}");
    let l = &lines[0];
    let j: J = serde_json::from_str(l).unwrap();
    assert_eq!(j["level"], "INFO");
    assert_eq!(j["span"]["request_id"], "t-1");
    assert_eq!(j["span"]["route"], "/{ds}/sparql");
    let f = &j["fields"];
    assert_eq!(f["message"], "completed");
    assert_eq!(f["dataset"], "ds");
    assert_eq!(f["operation"], "query");
    assert_eq!(f["outcome"], "ok");
    assert_eq!(f["status"], 200);
    assert_eq!(f["rows"], 9);
    // the scan produced the 9 rows, and the projection passed them on
    assert!(f["rows_produced"].as_u64().unwrap() >= 9, "{l}");
    assert!(f["mem_peak_bytes"].is_number(), "{l}");
    assert!(f["parse_ms"].is_number() && f["exec_ms"].is_number(), "{l}");
    assert!(
        f["total_ms"].is_number() && f["response_bytes"].is_number(),
        "{l}"
    );
    // neither the query nor the raw URI
    assert!(!l.contains("?o") && !l.contains("query="), "{l}");

    assert!(access_lines(false).is_empty());
}

// -------------------------------------------------------- write-time validation ------

/// Turn on `reject` validation of `ds`, then write: rejected, passed, skipped (a graph
/// outside the data graph). Returns the statuses.
#[cfg(feature = "shacl")]
async fn validated_writes(app: &Router) -> Vec<StatusCode> {
    const SHAPES: &str =
        "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://example.org/> .
        ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
          sh:property [ sh:path <http://xmlns.com/foaf/0.1/name> ; sh:minCount 1 ] .";
    let cfg = serde_json::json!({ "mode": "reject", "shapes": { "inline": SHAPES } });
    let put = Request::put("/$/validation/ds")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(cfg.to_string()))
        .unwrap();
    let r = send(app, put).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let mut out = Vec::new();
    for u in [
        "INSERT DATA { ex:eve a ex:Person }",
        "INSERT DATA { ex:frank a ex:Person ; foaf:name \"Frank\" }",
        "INSERT DATA { GRAPH ex:g2 { ex:x ex:p 1 } }",
    ] {
        let rq = Request::post("/ds/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(format!(
                "PREFIX ex: <http://example.org/> PREFIX foaf: <http://xmlns.com/foaf/0.1/> {u}"
            )))
            .unwrap();
        out.push(send(app, rq).await.status);
    }
    out
}

#[cfg(feature = "shacl")]
#[tokio::test]
async fn validation_metrics_count_writes_by_status_and_severity() {
    let s = server();
    assert_eq!(
        validated_writes(&s.app).await,
        [
            StatusCode::UNPROCESSABLE_ENTITY,
            StatusCode::OK,
            StatusCode::OK
        ]
    );
    let m = metrics(&s.app).await;
    for (series, v) in [
        (
            r#"sparkles_validation_total{dataset="ds",language="shacl",status="passed"}"#,
            1.0,
        ),
        (
            r#"sparkles_validation_total{dataset="ds",language="shacl",status="rejected"}"#,
            1.0,
        ),
        (
            r#"sparkles_validation_total{dataset="ds",language="shacl",status="skipped"}"#,
            1.0,
        ),
        (
            r#"sparkles_validation_total{dataset="ds",language="shacl",status="timeout"}"#,
            0.0,
        ),
        // the head's state is known once validation is on: writes are incremental
        (
            r#"sparkles_validation_duration_seconds_count{dataset="ds",language="shacl",strategy="incremental"}"#,
            2.0,
        ),
        (
            r#"sparkles_validation_duration_seconds_bucket{dataset="ds",language="shacl",strategy="incremental",le="+Inf"}"#,
            2.0,
        ),
        // each write validated its one new person
        (
            r#"sparkles_validation_focus_nodes_count{dataset="ds",language="shacl",strategy="incremental"}"#,
            2.0,
        ),
        (
            r#"sparkles_validation_focus_nodes_bucket{dataset="ds",language="shacl",strategy="incremental",le="1"}"#,
            2.0,
        ),
        (
            r#"sparkles_validation_focus_nodes_sum{dataset="ds",language="shacl",strategy="incremental"}"#,
            2.0,
        ),
        (
            r#"sparkles_validation_fallbacks_total{dataset="ds",language="shacl",reason="baseline"}"#,
            0.0,
        ),
        (
            r#"sparkles_validation_results_total{dataset="ds",language="shacl",severity="violation"}"#,
            1.0,
        ),
        (
            r#"sparkles_validation_results_total{dataset="ds",language="shacl",severity="warning"}"#,
            0.0,
        ),
        // a rejection is not a plain client error
        (
            r#"sparkles_requests_total{dataset="ds",operation="update",outcome="rejected"}"#,
            1.0,
        ),
        (
            r#"sparkles_requests_total{dataset="ds",operation="update",outcome="client_error"}"#,
            0.0,
        ),
    ] {
        assert_eq!(sample(&m, series), Some(v), "{series}\n{m}");
    }
    // no strategy without validations
    assert!(!m.contains(r#"strategy="full""#), "{m}");

    // datasets beyond the label cap share `$other`
    let s = server_with(|st| st.metrics = sparkles_runtime::obs::Metrics::new(true, 0));
    validated_writes(&s.app).await;
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(
            &m,
            r#"sparkles_validation_total{dataset="$other",language="shacl",status="rejected"}"#
        ),
        Some(1.0),
        "{m}"
    );
    assert!(!m.contains(r#"dataset="ds""#), "{m}");
}

#[cfg(feature = "shacl")]
#[test]
fn access_log_carries_the_validation_status() {
    let lines = access_lines_of(|| async {
        let s = server_with(|st| st.access_log = true);
        validated_writes(&s.app).await;
    });
    let updates: Vec<J> = lines
        .iter()
        .map(|l| serde_json::from_str::<J>(l).unwrap()["fields"].clone())
        .filter(|f| f["operation"] == "update")
        .collect();
    assert_eq!(updates.len(), 3, "{lines:#?}");
    let got: Vec<_> = updates
        .iter()
        .map(|f| (f["outcome"].clone(), f["validation"].clone()))
        .collect();
    assert_eq!(
        got,
        [
            ("rejected".into(), "rejected".into()),
            ("ok".into(), "passed".into()),
            ("ok".into(), "skipped".into()),
        ]
    );
    assert!(updates.iter().all(|f| f["validation_ms"].is_number()));
    // requests without validation have no such fields
    let admin = lines
        .iter()
        .map(|l| serde_json::from_str::<J>(l).unwrap()["fields"].clone())
        .find(|f| f["operation"] == "admin")
        .unwrap();
    assert!(admin.get("validation").is_none(), "{admin}");
}

// ----------------------------------------------------------------- cancellation ------

#[tokio::test]
async fn client_disconnect_cancels_the_query() {
    let s = server_with(|st| st.limits.query_memory_bytes = None);
    // a long chain: `?x ex:next* ?y` runs a long walk from every node
    let chain = s.state.attach("chain", DbType::Mem, None).unwrap();
    let mut nt = String::new();
    for i in 0..3000 {
        nt.push_str(&format!("<urn:n{i}> <urn:next> <urn:n{}> .\n", i + 1));
    }
    chain
        .store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let heavy = Request::post("/chain/sparql?timeout=30")
        .header(header::CONTENT_TYPE, "application/sparql-query")
        .body(Body::from(
            "SELECT (COUNT(*) AS ?n) WHERE { ?x <urn:next>* ?y }",
        ))
        .unwrap();
    let app = s.app.clone();
    let task = tokio::spawn(async move { app.oneshot(heavy).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(&m, r#"sparkles_requests_active{operation="query"}"#),
        Some(1.0),
        "the query must still be running: {m}"
    );
    task.abort();
    let cancelled =
        r#"sparkles_requests_total{dataset="chain",operation="query",outcome="cancelled"}"#;
    let active = r#"sparkles_requests_active{operation="query"}"#;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let m = metrics(&s.app).await;
        if sample(&m, cancelled) == Some(1.0) && sample(&m, active) == Some(0.0) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{m}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn error_bodies_carry_the_request_id() {
    let s = server();
    let r = get(&s.app, "/nope/sparql?query=ASK%7B%7D").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let j = r.json();
    assert_eq!(j["requestId"], r.header("x-request-id"), "{j}");
    assert!(j["error"].as_str().unwrap().contains("nope"));
    // an incoming id is the one reported
    let r = get_with(
        &s.app,
        "/ds/sparql?query=SELEC",
        "x-request-id",
        "client-42",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["requestId"], "client-42");
    assert_eq!(r.header("content-length"), r.body.len().to_string());
}

#[tokio::test]
async fn cursor_formats_send_and_deferred_completion_match_eager() {
    let s = server();
    for format in ["json", "xml", "csv", "tsv"] {
        let uri = format!("{ALL}&format={format}");
        let eager = get(&s.app, &format!("{uri}&execution=eager")).await;
        let res = s
            .app
            .clone()
            .oneshot(
                Request::get(format!("{uri}&execution=streaming"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], eager.headers["content-type"]);
        assert_eq!(
            res.headers()["sparkles-commit"],
            eager.headers["sparkles-commit"]
        );
        let before = metrics(&s.app).await;
        let expected = sample(
            &before,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#,
        )
        .unwrap();
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), eager.body);
        let after = metrics(&s.app).await;
        assert_eq!(
            sample(
                &after,
                r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#
            ),
            Some(expected + 1.0)
        );
    }
    for n in [0, 1, 3] {
        let r = get(
            &s.app,
            &format!("{ALL}&execution=streaming&format=json&send={n}"),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["results"]["bindings"].as_array().unwrap().len(), n);
    }
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(&m, r#"sparkles_result_rows_total{dataset="ds"}"#),
        Some(76.0)
    );
}

#[tokio::test]
async fn cursor_rejects_unsupported_modes_and_preserves_early_errors() {
    let s = server();
    for (uri, status) in [
        (
            format!("{ALL}&execution=bad&format=json"),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/ds/sparql?execution=streaming&format=json&query=SELEKT".into(),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let r = get(&s.app, &uri).await;
        assert_eq!(r.status, status, "{uri}: {}", r.text());
        assert!(!r.header("x-request-id").is_empty());
    }
    let s = server_with(|st| st.limits.max_result_bytes = Some(20));
    let r = get(&s.app, &format!("{ALL}&execution=streaming&format=json")).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["budget"], "result-bytes");
}

#[tokio::test]
async fn dropped_cursor_response_reports_cancelled_after_body_lifetime() {
    let s = server();
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("{ALL}&execution=streaming&format=json"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let before = metrics(&s.app).await;
    assert_eq!(
        sample(
            &before,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#
        ),
        None
    );
    drop(res);
    // The response starts after the cursor's first batch, so the producer can still be
    // running here. The request completes once it notices the dropped body.
    let after = metrics_once(
        &s.app,
        r#"sparkles_request_duration_seconds_count{dataset="ds",operation="query"}"#,
        1.0,
    )
    .await;
    assert_eq!(
        sample(
            &after,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="cancelled"}"#
        ),
        Some(1.0),
        "{after}"
    );
    assert_eq!(
        sample(
            &after,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#
        ),
        Some(0.0),
        "{after}"
    );
}

#[tokio::test]
async fn native_cursor_metadata_records_completion_and_send_without_full_execution() {
    let s = server();
    for (cap, status, total) in [
        (None, "complete", serde_json::json!(9)),
        (Some(1), "stopped", J::Null),
        (Some(0), "stopped", J::Null),
    ] {
        let uri = format!(
            "{ALL}&execution=streaming&format=sparkles{}",
            cap.map_or(String::new(), |n| format!("&send={n}"))
        );
        let r = get(&s.app, &uri).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let j = r.json();
        assert_eq!(j["meta"]["status"], status);
        assert_eq!(j["meta"]["totalRows"], total);
        assert_eq!(j["meta"]["sentRows"], cap.unwrap_or(9));
        assert_eq!(
            j["meta"]["datasetId"],
            s.state.get("ds").unwrap().store.dataset_id().to_string()
        );
    }
}

#[tokio::test]
async fn late_cursor_byte_budget_aborts_and_reports_once() {
    let s = server_with(|st| {
        st.limits.max_result_bytes =
            Some((super::stream::STREAM_AFTER + super::stream::CHUNK * 2) as u64)
    });
    let data = (0..5000)
        .map(|i| format!("<urn:big:{i}> <urn:big> \"{}\" .\n", "x".repeat(512)))
        .collect::<String>();
    s.state
        .get("ds")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let res = s.app.clone().oneshot(Request::get("/ds/sparql?execution=streaming&format=tsv&query=SELECT%20%3Fs%20%3Fo%20%7B%3Fs%20%3Curn:big%3E%20%3Fo%7D")
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "headers must precede the later budget failure"
    );
    assert!(
        axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .is_err(),
        "partial TSV must not end successfully"
    );
    let m = metrics(&s.app).await;
    assert_eq!(
        sample(
            &m,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="budget"}"#
        ),
        Some(1.0)
    );
    assert_eq!(
        sample(
            &m,
            r#"sparkles_budget_exceeded_total{dataset="ds",budget="result-bytes"}"#
        ),
        Some(1.0)
    );
    assert_eq!(
        sample(
            &m,
            r#"sparkles_request_duration_seconds_count{dataset="ds",operation="query"}"#
        ),
        Some(1.0)
    );
    assert!(
        sample(
            &m,
            r#"sparkles_response_bytes_total{dataset="ds",operation="query"}"#
        )
        .unwrap()
            >= super::stream::STREAM_AFTER as f64
    );
}

/// An eager SELECT whose serialized answer reaches `--max-result-mb` after its body has
/// started to stream aborts the transfer in every result format, and the access log and
/// the metrics record the outcome `budget` with the rows and bytes the client received.
#[test]
fn late_eager_byte_budget_aborts_and_reports_the_rows_sent() {
    const ROWS: usize = 5000;
    for format in ["tsv", "csv", "json", "xml", "sparkles", "thrift"] {
        let mut received = Vec::new();
        let mut metrics_text = String::new();
        let lines = access_lines_of(|| async {
            let s = server_with(|st| {
                st.access_log = true;
                st.limits.max_result_bytes =
                    Some((super::stream::STREAM_AFTER + super::stream::CHUNK * 2) as u64);
            });
            let data = (0..ROWS)
                .map(|i| format!("<urn:big:{i}> <urn:big> \"{}\" .\n", "x".repeat(512)))
                .collect::<String>();
            s.state
                .get("ds")
                .unwrap()
                .store
                .load(&[Source::from_bytes(
                    data.into_bytes(),
                    oxrdfio::RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            let uri = format!(
                "/ds/sparql?execution=eager&format={format}&query=SELECT%20%3Fs%20%3Fo%20%7B%3Fs%20%3Curn:big%3E%20%3Fo%7D"
            );
            let res = s
                .app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                StatusCode::OK,
                "{format}: headers must precede the later budget failure"
            );
            assert!(res.headers().get(header::CONTENT_LENGTH).is_none(), "{format}");
            let mut body = res.into_body().into_data_stream();
            let mut failed = false;
            while let Some(chunk) = futures_util::StreamExt::next(&mut body).await {
                match chunk {
                    Ok(bytes) => received.extend_from_slice(&bytes),
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            assert!(failed, "{format}: a partial answer must not end successfully");
            metrics_text = metrics(&s.app).await;
        })
        .into_iter()
        .filter(|l| l.contains(r#""route":"/{ds}/sparql""#))
        .collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{format}: {lines:#?}");
        let j: J = serde_json::from_str(&lines[0]).unwrap();
        let f = &j["fields"];
        assert_eq!(f["outcome"], "budget", "{format}: {f}");
        assert_eq!(f["status"], 200, "{format}: {f}");
        assert_eq!(
            f["response_bytes"].as_u64(),
            Some(received.len() as u64),
            "{format}: the bytes logged are the bytes received"
        );
        let rows = f["rows"].as_u64().unwrap();
        assert!(rows > 0 && rows < ROWS as u64, "{format}: {f}");
        if matches!(format, "tsv" | "csv") {
            // every whole line after the header is a row the client received
            let lines = received.iter().filter(|&&b| b == b'\n').count() as u64;
            assert_eq!(
                rows,
                lines - 1,
                "{format}: the rows logged are the rows received"
            );
        }
        assert_eq!(
            sample(
                &metrics_text,
                r#"sparkles_requests_total{dataset="ds",operation="query",outcome="budget"}"#
            ),
            Some(1.0),
            "{format}: {metrics_text}"
        );
        assert_eq!(
            sample(
                &metrics_text,
                r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#
            ),
            Some(0.0),
            "{format}"
        );
        assert_eq!(
            sample(
                &metrics_text,
                r#"sparkles_budget_exceeded_total{dataset="ds",budget="result-bytes"}"#
            ),
            Some(1.0),
            "{format}"
        );
        assert_eq!(
            sample(
                &metrics_text,
                r#"sparkles_response_bytes_total{dataset="ds",operation="query"}"#
            ),
            Some(received.len() as f64),
            "{format}"
        );
    }
}

/// A streamed SELECT whose answer reaches `--max-result-mb` after its body has started
/// aborts the transfer in every cursor format, and the access log records the rows the
/// client received, as it does for an eager answer, and not the rows the cursor produced.
#[test]
fn late_streamed_byte_budget_aborts_and_reports_the_rows_sent() {
    const ROWS: usize = 5000;
    for format in ["tsv", "csv", "json", "xml", "sparkles"] {
        let mut received = Vec::new();
        let mut metrics_text = String::new();
        let lines = access_lines_of(|| async {
            let s = server_with(|st| {
                st.access_log = true;
                st.limits.max_result_bytes =
                    Some((super::stream::STREAM_AFTER + super::stream::CHUNK * 2) as u64);
            });
            let data = (0..ROWS)
                .map(|i| format!("<urn:big:{i}> <urn:big> \"{}\" .\n", "x".repeat(512)))
                .collect::<String>();
            s.state
                .get("ds")
                .unwrap()
                .store
                .load(&[Source::from_bytes(
                    data.into_bytes(),
                    oxrdfio::RdfFormat::NTriples,
                    None,
                )])
                .unwrap();
            let uri = format!(
                "/ds/sparql?execution=streaming&format={format}&query=SELECT%20%3Fs%20%3Fo%20%7B%3Fs%20%3Curn:big%3E%20%3Fo%7D"
            );
            let res = s
                .app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                StatusCode::OK,
                "{format}: headers must precede the later budget failure"
            );
            assert!(res.headers().get(header::CONTENT_LENGTH).is_none(), "{format}");
            let mut body = res.into_body().into_data_stream();
            let mut failed = false;
            while let Some(chunk) = futures_util::StreamExt::next(&mut body).await {
                match chunk {
                    Ok(bytes) => received.extend_from_slice(&bytes),
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            assert!(failed, "{format}: a partial answer must not end successfully");
            metrics_text = metrics(&s.app).await;
        })
        .into_iter()
        .filter(|l| l.contains(r#""route":"/{ds}/sparql""#))
        .collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{format}: {lines:#?}");
        let j: J = serde_json::from_str(&lines[0]).unwrap();
        let f = &j["fields"];
        assert_eq!(f["outcome"], "budget", "{format}: {f}");
        assert_eq!(f["status"], 200, "{format}: {f}");
        assert_eq!(
            f["response_bytes"].as_u64(),
            Some(received.len() as u64),
            "{format}: the bytes logged are the bytes received"
        );
        let rows = f["rows"].as_u64().unwrap();
        assert!(rows > 0 && rows < ROWS as u64, "{format}: {f}");
        if matches!(format, "tsv" | "csv") {
            // every whole line after the header is a row the client received
            let lines = received.iter().filter(|&&b| b == b'\n').count() as u64;
            assert_eq!(
                rows,
                lines - 1,
                "{format}: the rows logged are the rows received"
            );
        }
        assert_eq!(
            sample(
                &metrics_text,
                r#"sparkles_requests_total{dataset="ds",operation="query",outcome="budget"}"#
            ),
            Some(1.0),
            "{format}: {metrics_text}"
        );
        assert_eq!(
            sample(
                &metrics_text,
                r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#
            ),
            Some(0.0),
            "{format}"
        );
        assert_eq!(
            sample(
                &metrics_text,
                r#"sparkles_budget_exceeded_total{dataset="ds",budget="result-bytes"}"#
            ),
            Some(1.0),
            "{format}"
        );
        assert_eq!(
            sample(
                &metrics_text,
                r#"sparkles_response_bytes_total{dataset="ds",operation="query"}"#
            ),
            Some(received.len() as f64),
            "{format}"
        );
    }
}

/// A body cut by `--max-result-mb` while its reader has stopped reading cannot send the
/// chunk it had buffered, because the idle timer ends the transfer first. The rows logged
/// are the rows whose ends lie in the bytes the transport accepted, which leaves out the
/// rows of that unsent chunk (item 243). Short rows end many to a piece of the writer's
/// buffer. Rows longer than the buffer go to the transport as direct writes, which are
/// copied into its buffer in parts, and rows longer than a chunk end in a later chunk
/// than the one they start in.
#[test]
fn a_failed_budget_flush_reports_only_the_rows_sent() {
    let chunk = super::stream::CHUNK;
    for (rows, len) in [(5000, 512), (120, 20 << 10), (40, chunk + chunk / 8)] {
        for format in ["tsv", "thrift"] {
            failed_budget_flush_case(rows, len, format);
        }
    }
}

/// A body that the result-size budget stops before the response is committed is answered
/// with 507, and none of its rows reached the client, so the access log reports no rows,
/// even though whole rows had already been copied into the buffer that the error
/// discards.
#[test]
fn a_budget_error_before_the_commit_reports_no_rows() {
    // The budget lets several of the writer's 8 KiB pieces through and refuses a later
    // one, below both the eager switch and a stream's first bytes.
    let budget = 40 << 10;
    assert!(budget < super::stream::FIRST_BYTES_AFTER);
    let data = (0..5000)
        .map(|i| format!("<urn:big:{i}> <urn:big> \"{}\" .\n", "x".repeat(512)))
        .collect::<String>();
    for execution in ["eager", "streaming"] {
        for format in ["tsv", "thrift"] {
            let lines = access_lines_of(|| async {
                let s = server_with(|st| {
                    st.access_log = true;
                    st.limits.max_result_bytes = Some(budget as u64);
                });
                s.state
                    .get("ds")
                    .unwrap()
                    .store
                    .load(&[Source::from_bytes(
                        data.clone().into_bytes(),
                        oxrdfio::RdfFormat::NTriples,
                        None,
                    )])
                    .unwrap();
                let uri = format!(
                    "/ds/sparql?execution={execution}&format={format}&query=SELECT%20%3Fs%20%3Fo%20%7B%3Fs%20%3Curn:big%3E%20%3Fo%7D"
                );
                let r = get(&s.app, &uri).await;
                assert_eq!(
                    r.status,
                    StatusCode::INSUFFICIENT_STORAGE,
                    "{execution} {format}: {}",
                    r.text()
                );
            })
            .into_iter()
            .filter(|l| l.contains(r#""route":"/{ds}/sparql""#))
            .collect::<Vec<_>>();
            assert_eq!(lines.len(), 1, "{execution} {format}: {lines:#?}");
            let j: J = serde_json::from_str(&lines[0]).unwrap();
            let f = &j["fields"];
            assert_eq!(f["outcome"], "budget", "{execution} {format}: {f}");
            assert_eq!(f["status"], 507, "{execution} {format}: {f}");
            assert!(
                f.get("rows").is_none_or(J::is_null),
                "{execution} {format}: an error response sent no rows: {f}"
            );
        }
    }
}

#[test]
fn http1_fixed_length_cursor_responses_keep_their_status() {
    use super::cursor::{AutoOutcome, AutoRequest, run_in_place_with_mode};
    use super::{OutFormat, Params, inline::QuickQueries, stream};
    use sparkles::sparql::{ExecutionMode, results::SolutionsFormat};
    use tracing::instrument::WithSubscriber;

    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    runtime.worker_threads(2);
    let lines = access_lines_with_runtime(runtime, || async {
        let s = server_with(|st| st.access_log = true);
        let ds = s.state.get("ds").unwrap();
        let payload = "x".repeat(256);
        let data: String = (0..2000)
            .map(|i| format!("<urn:fixed:{i}> <urn:fixed:p> \"{payload}\" .\n"))
            .collect();
        ds.store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        // Exercise the in-place cursor response path directly.
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let app = Router::new()
            .route(
                "/ds/sparql",
                axum::routing::post({
                    let state = s.state.clone();
                    move |uri: axum::http::Uri, query: String| {
                        let (options, guard) = super::query_options_for_test(&state, &ds);
                        let ds = ds.clone();
                        async move {
                            let key = QuickQueries::key(&ds.name, &query);
                            let outcome = run_in_place_with_mode(
                                ds,
                                AutoRequest {
                                    timeouts: stream::Timeouts::default(),
                                    query,
                                    options,
                                    at: None,
                                    params: &Params(Default::default()),
                                    uri: &uri,
                                    guard,
                                    limit: Some(48 << 10),
                                    format: SolutionsFormat::Tsv,
                                    thrift: false,
                                    rdf_format: OutFormat::Rdf(oxrdfio::RdfFormat::NTriples),
                                    native_graph: false,
                                    prefixes: Default::default(),
                                    io: None,
                                    quick_key: key,
                                },
                                ExecutionMode::Streaming,
                            )
                            .await
                            .unwrap_or_else(|e| panic!("cursor failed to open: {} {}", e.0, e.1));
                            let AutoOutcome::Responded(response) = outcome else {
                                panic!("expected a cursor response");
                            };
                            if response.status().is_success() {
                                assert_eq!(super::cursor::route_stats::in_place_whole(key), 1);
                            }
                            response
                        }
                    }
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                s.state.clone(),
                sparkles_runtime::obs::observe,
            ))
            .layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    next.run(req).with_subscriber(dispatch.clone())
                },
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/ds/sparql", listener.local_addr().unwrap());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let client = reqwest::Client::builder()
            .http1_only()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        for (id, query, status, empty) in [
            (
                "fixed-whole",
                "SELECT ?s WHERE { ?s <urn:fixed:p> ?o }",
                StatusCode::OK,
                false,
            ),
            (
                "fixed-empty",
                "CONSTRUCT { ?s <urn:fixed:empty> ?o } WHERE { ?s <urn:fixed:empty> ?o }",
                StatusCode::OK,
                true,
            ),
            (
                "fixed-budget",
                "SELECT ?s ?o WHERE { ?s <urn:fixed:p> ?o }",
                StatusCode::INSUFFICIENT_STORAGE,
                false,
            ),
        ] {
            let response = client
                .post(&url)
                .header(header::CONTENT_TYPE, "application/sparql-query")
                .header("x-request-id", id)
                .body(query)
                .send()
                .await
                .unwrap();
            assert_eq!(response.version(), reqwest::Version::HTTP_11);
            assert_eq!(response.status(), status);
            let len: usize = response.headers()[header::CONTENT_LENGTH]
                .to_str()
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(len == 0, empty);
            assert_eq!(response.bytes().await.unwrap().len(), len);
        }

        stop.send(()).unwrap();
        server.await.unwrap();
    });

    let mut observed = lines
        .iter()
        .map(|line| {
            let log: J = serde_json::from_str(line).unwrap();
            (
                log["span"]["request_id"].as_str().unwrap().to_owned(),
                log["fields"]["status"].as_u64().unwrap(),
                log["fields"]["outcome"].as_str().unwrap().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    observed.sort_unstable();
    assert_eq!(
        observed,
        [
            ("fixed-budget".into(), 507, "budget".into()),
            ("fixed-empty".into(), 200, "ok".into()),
            ("fixed-whole".into(), 200, "ok".into()),
        ]
    );
}

/// The end offset of every row of a whole SPARQL Results Thrift body of `?s ?o`, whose rows
/// the TSV body `tsv` holds in the same order, from the library's encoder.
fn thrift_row_ends(tsv: &[u8], thrift: &[u8]) -> Vec<usize> {
    let vars = ["s".to_string(), "o".to_string()];
    let mut out = sparkles::jena_formats::ThriftResults::new(Vec::new(), &vars).unwrap();
    let mut ends = Vec::new();
    for line in std::str::from_utf8(tsv).unwrap().lines().skip(1) {
        let (s, o) = line.split_once('\t').unwrap();
        let s = oxrdf::NamedNode::new(s.trim_start_matches('<').trim_end_matches('>')).unwrap();
        let o = oxrdf::Literal::new_simple_literal(o.trim_matches('"'));
        out.row(&[Some(s.into()), Some(o.into())]).unwrap();
        ends.push(out.get_mut().len());
    }
    let whole = out.finish().unwrap();
    assert_eq!(whole, thrift, "the test's encoding is the server's");
    ends
}

fn failed_budget_flush_case(rows: usize, len: usize, format: &str) {
    let data = (0..rows)
        .map(|i| format!("<urn:big:{i}> <urn:big> \"{}\" .\n", "x".repeat(len)))
        .collect::<String>();
    let load = |s: &Server| {
        s.state
            .get("ds")
            .unwrap()
            .store
            .load(&[Source::from_bytes(
                data.clone().into_bytes(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
    };
    for execution in ["eager", "streaming"] {
        let uri_in = |format: &str| {
            format!(
                "/ds/sparql?execution={execution}&format={format}&query=SELECT%20%3Fs%20%3Fo%20%7B%3Fs%20%3Curn:big%3E%20%3Fo%7D"
            )
        };
        let uri = uri_in(format);
        // the whole body, and the whole TSV body, from a server without the budget
        let (mut whole, mut tsv) = (Vec::new(), Vec::new());
        access_lines_of(|| async {
            let s = server_with(|st| st.limits.max_result_bytes = None);
            load(&s);
            for (format, out) in [(format, &mut whole), ("tsv", &mut tsv)] {
                let res = s
                    .app
                    .clone()
                    .oneshot(Request::get(uri_in(format)).body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                *out = axum::body::to_bytes(res.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .to_vec();
            }
        });
        let ends: Vec<usize> = if format == "thrift" {
            thrift_row_ends(&tsv, &whole)
        } else {
            whole
                .iter()
                .enumerate()
                .filter_map(|(i, &b)| (b == b'\n').then_some(i + 1))
                .skip(1)
                .collect()
        };
        // The switch sends `switch + 1` bytes, then `CHANNEL_CAP - 1` full chunks fill
        // the channel while the reader reads nothing. A streaming request switches at
        // `FIRST_BYTES_AFTER`. Choose the budget at the first encoded row end strictly
        // past the full queue so the admitted prefix leaves a partial chunk buffered for
        // the final flush and the next row fails the budget.
        let switch = if execution == "eager" {
            super::stream::STREAM_AFTER
        } else {
            super::stream::FIRST_BYTES_AFTER
        };
        let full_queue = switch + 1 + super::stream::CHUNK * (super::stream::CHANNEL_CAP - 1);
        // `RowOut` buffers short rows in 8 KiB pieces before writing to `LimitedWriter`,
        // so leave at least two pieces past `full_queue` for short rows while keeping the
        // admitted tail under one `CHUNK` so the producer blocks in the final budget flush.
        let min_accepted = if len < (8 << 10) {
            full_queue + (16 << 10)
        } else {
            full_queue + 1
        };
        let accepted = *ends
            .iter()
            .find(|&&end| end >= min_accepted)
            .unwrap_or_else(|| {
                panic!(
                    "{execution} {format} {len}: body ({}) did not reach min_accepted ({min_accepted})",
                    whole.len()
                )
            });
        assert!(
            accepted < whole.len(),
            "{execution} {format} {len}: accepted ({accepted}) must leave a refused row"
        );
        assert!(
            accepted - full_queue < super::stream::CHUNK,
            "{execution} {format} {len}: accepted ({accepted}) must leave a partial chunk beyond full_queue ({full_queue})"
        );
        let lines = access_lines_of(|| async {
            let s = server_with(|st| {
                st.access_log = true;
                st.stream_idle_timeout = Duration::from_millis(300);
                st.limits.max_result_bytes = Some(accepted as u64);
            });
            load(&s);
            let res = s
                .app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK, "{execution} {len}");
            // the idle timer ends the transfer while the budget flush waits for room
            tokio::time::sleep(Duration::from_millis(1500)).await;
            drop(res);
        })
        .into_iter()
        .filter(|l| l.contains(r#""route":"/{ds}/sparql""#))
        .collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{execution} {format} {len}: {lines:#?}");
        let j: J = serde_json::from_str(&lines[0]).unwrap();
        let f = &j["fields"];
        assert_eq!(f["outcome"], "budget", "{execution} {format} {len}: {f}");
        let bytes = f["response_bytes"].as_u64().unwrap() as usize;
        assert_eq!(
            bytes, full_queue,
            "{execution} {format} {len}: logged bytes must exclude the unsent partial chunk ({accepted} - {full_queue} bytes): {f}"
        );
        // every whole row within the bytes the transport accepted
        let sent = ends.iter().filter(|&&end| end <= bytes).count() as u64;
        assert_eq!(
            f["rows"].as_u64(),
            Some(sent),
            "{execution} {format} {len}: the rows logged are the rows in the {bytes} bytes sent: {f}"
        );
    }
}

/// A HEAD request for a large eager answer gets its headers, and the server drops the
/// streamed body on purpose. That is recorded as a complete request, not a cancelled one.
#[tokio::test]
async fn head_of_a_streamed_eager_answer_is_recorded_as_ok() {
    let s = server_with(|st| st.limits.max_result_bytes = None);
    let data = (0..5000)
        .map(|i| format!("<urn:big:{i}> <urn:big> \"{}\" .\n", "x".repeat(512)))
        .collect::<String>();
    s.state
        .get("ds")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    for execution in ["eager", "streaming"] {
        let uri = format!(
            "/ds/sparql?execution={execution}&format=tsv&query=SELECT%20%3Fs%20%3Fo%20%7B%3Fs%20%3Curn:big%3E%20%3Fo%7D"
        );
        let r = send(&s.app, Request::head(uri).body(Body::empty()).unwrap()).await;
        assert_eq!(r.status, StatusCode::OK, "{execution}");
        assert!(r.body.is_empty(), "{execution}");
    }
    // the producer reports once it notices the dropped body
    let m = metrics_once(
        &s.app,
        r#"sparkles_request_duration_seconds_count{dataset="ds",operation="query"}"#,
        2.0,
    )
    .await;
    assert_eq!(
        sample(
            &m,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="ok"}"#
        ),
        Some(2.0),
        "{m}"
    );
    assert_eq!(
        sample(
            &m,
            r#"sparkles_requests_total{dataset="ds",operation="query",outcome="cancelled"}"#
        ),
        Some(0.0),
        "{m}"
    );
}

#[tokio::test]
async fn cursor_graph_and_ask_formats_use_the_negotiated_query_form() {
    let s = server();
    for query in ["ASK { ?s ?p ?o }", "ASK { ?s <urn:absent> ?o }"] {
        let uri = format!(
            "/ds/sparql?query={}",
            form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>()
        );
        for fmt in ["json", "xml", "csv", "tsv", "sparkles"] {
            let eager = get(&s.app, &format!("{uri}&format={fmt}&execution=eager")).await;
            let pull = get(&s.app, &format!("{uri}&format={fmt}&execution=streaming")).await;
            assert_eq!(pull.status, StatusCode::OK, "{}", pull.text());
            assert_eq!(pull.headers["content-type"], eager.headers["content-type"]);
            if fmt == "sparkles" {
                assert_eq!(pull.json()["boolean"], eager.json()["boolean"]);
            } else {
                assert_eq!(pull.body, eager.body);
            }
        }
    }
    let query = "CONSTRUCT { ?s <urn:q> ?o } WHERE { ?s ?p ?o }";
    let uri = format!(
        "/ds/sparql?query={}",
        form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>()
    );
    for fmt in [
        "nt",
        "nq",
        "ttl",
        "trig",
        "rdf",
        "trix",
        "rdf-json",
        "rdf-thrift",
        "rdf-protobuf",
    ] {
        let pull = get(&s.app, &format!("{uri}&format={fmt}&execution=streaming")).await;
        assert_eq!(pull.status, StatusCode::OK, "{fmt}: {}", pull.text());
        assert!(!pull.body.is_empty());
    }
    let pull = get_with(
        &s.app,
        &format!("{uri}&execution=streaming&format=sparkles&send=1"),
        "accept",
        "application/x-sparkles+json",
    )
    .await;
    assert_eq!(pull.status, StatusCode::OK, "{}", pull.text());
    let doc = pull.json();
    // a default-graph statement is a triple, as in the eager document
    assert_eq!(doc["triples"].as_array().unwrap().len(), 1);
    assert_eq!(doc["triples"][0].as_array().unwrap().len(), 3);
    assert_eq!(doc["meta"]["status"], "stopped");
}

#[tokio::test]
async fn automatic_thrift_results_match_eager() {
    let s = server();
    let eager = get(&s.app, &format!("{ALL}&format=thrift&execution=eager")).await;
    let auto = get(&s.app, &format!("{ALL}&format=thrift&execution=auto")).await;
    assert_eq!(auto.status, StatusCode::OK, "{}", auto.text());
    assert_eq!(auto.headers["content-type"], eager.headers["content-type"]);
    assert_eq!(auto.body, eager.body);
}

#[tokio::test]
async fn automatic_small_queries_preserve_eager_results() {
    let s = server();
    for fmt in ["json", "xml", "csv", "tsv"] {
        let eager = get(&s.app, &format!("{ALL}&format={fmt}&execution=eager")).await;
        let auto = get(&s.app, &format!("{ALL}&format={fmt}&execution=auto")).await;
        assert_eq!(auto.status, StatusCode::OK, "{}", auto.text());
        assert_eq!(auto.body, eager.body);
    }
}

#[tokio::test]
async fn cache_capacities_are_server_wide_and_unlabelled() {
    let s = server();
    s.state.attach("other", DbType::Mem, None).unwrap();
    let m = metrics(&s.app).await;
    let sizes = sparkles::store::caches::CacheSizes::default();
    assert_eq!(
        sample(&m, "sparkles_block_cache_capacity_bytes"),
        Some(sizes.blocks as f64)
    );
    assert_eq!(
        sample(&m, "sparkles_result_cache_capacity_bytes"),
        Some(sizes.results as f64)
    );
    // the bytes and counters stay per dataset
    for ds in ["ds", "other"] {
        let series = format!("sparkles_block_cache_bytes{{dataset=\"{ds}\"}}");
        assert!(sample(&m, &series).is_some(), "{series}");
    }
    assert!(!m.contains("sparkles_block_cache_capacity_bytes{"));
}

/// Rows of the scan that automatic execution streams, which used to need 1,000 or more.
const AUTO_SCAN_TEST_ROWS: usize = 1_200;

/// A dataset `big` of `AUTO_SCAN_TEST_ROWS` `<urn:s{i}> <urn:p> {i}` triples in one
/// immutable base.
fn auto_scan_integers(s: &Server) {
    let mut data = String::with_capacity(AUTO_SCAN_TEST_ROWS * 32);
    for i in 0..AUTO_SCAN_TEST_ROWS {
        data.push_str(&format!("<urn:s{i}> <urn:p> {i} .\n"));
    }
    let ds = s.state.attach("big", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
}

/// A dataset `big` of `AUTO_SCAN_TEST_ROWS` triples whose shared 3 KiB literal produces
/// ~3.7 MiB of TSV, crossing the 1 MiB + 15×64 KiB stream channel buffer without loading
/// a million triples.
fn auto_scan_wide(s: &Server) {
    let payload = "x".repeat(3 << 10);
    let mut data = String::with_capacity(AUTO_SCAN_TEST_ROWS * ((3 << 10) + 32));
    for i in 0..AUTO_SCAN_TEST_ROWS {
        data.push_str(&format!("<urn:s{i}> <urn:p> \"{payload}\" .\n"));
    }
    let ds = s.state.attach("big", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
}

const BIG_SCAN: &str =
    "/big/sparql?query=SELECT%20%3Fs%20%3Fo%20WHERE%20%7B%3Fs%20%3Curn%3Ap%3E%20%3Fo%7D";

#[tokio::test]
async fn the_default_streams_a_large_scan_and_eager_opts_out() {
    let s = server();
    auto_scan_wide(&s);
    // the default is automatic: the scan streams and stops after the rows it sends
    let auto = get(&s.app, &format!("{BIG_SCAN}&format=sparkles&send=10")).await;
    assert_eq!(auto.status, StatusCode::OK, "{}", auto.text());
    let j = auto.json();
    assert_eq!(j["meta"]["status"], "stopped");
    assert_eq!(j["meta"]["totalRows"], J::Null);
    assert_eq!(j["meta"]["sentRows"], 10);
    // `execution=eager` runs the whole scan and reports its total
    let eager = get(
        &s.app,
        &format!("{BIG_SCAN}&format=sparkles&send=10&execution=eager"),
    )
    .await;
    assert_eq!(eager.status, StatusCode::OK, "{}", eager.text());
    let j = eager.json();
    assert_eq!(j["meta"]["totalRows"], AUTO_SCAN_TEST_ROWS);
    assert_eq!(j["meta"]["sentRows"], 10);
    // the whole streamed answer has the eager rows in the eager order
    let streamed = get(&s.app, &format!("{BIG_SCAN}&format=tsv")).await;
    let collected = get(&s.app, &format!("{BIG_SCAN}&format=tsv&execution=eager")).await;
    assert_eq!(streamed.status, StatusCode::OK);
    assert!(streamed.header("content-length").is_empty());
    assert_eq!(streamed.body, collected.body);
    // A request whose row budget the scan is expected to pass stays eager, so it fails
    // with a status before any output instead of partway through a stream.
    let capped = get(&s.app, &format!("{BIG_SCAN}&format=tsv&max-rows=500")).await;
    assert_eq!(
        capped.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        capped.text()
    );
    // A lowered result-size budget does not keep a scan eager. It streams, and a result
    // that passes the budget within the first 1 MiB is refused with a status before any
    // output, as the server-wide budget refuses it.
    let small = get(
        &s.app,
        &format!("{BIG_SCAN}&format=sparkles&send=10&max-result-mb=64"),
    )
    .await;
    assert_eq!(small.status, StatusCode::OK, "{}", small.text());
    assert_eq!(small.json()["meta"]["status"], "stopped");
    let tiny = get(&s.app, &format!("{BIG_SCAN}&format=tsv&max-result-mb=1")).await;
    assert_eq!(
        tiny.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        tiny.text()
    );
    assert_eq!(tiny.json()["budget"], "result-bytes");
    // a scan expected to pass `max-rows-produced` stays eager and fails before any output
    let produced = get(
        &s.app,
        &format!("{BIG_SCAN}&format=tsv&max-rows-produced=500"),
    )
    .await;
    assert_eq!(
        produced.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        produced.text()
    );
}

/// SPARQL Results Thrift has a cursor writer, so the default, automatic execution streams a
/// large scan in it from the cursor, with the bytes of the eager answer.
#[test]
fn the_default_streams_thrift_with_the_eager_bytes() {
    let mut bodies = Vec::new();
    let lines = access_lines_of(|| async {
        let s = server_with(|st| st.access_log = true);
        auto_scan_integers(&s);
        for execution in ["", "&execution=eager", "&execution=streaming"] {
            let r = get(&s.app, &format!("{BIG_SCAN}&format=thrift{execution}")).await;
            assert_eq!(
                r.status,
                StatusCode::OK,
                "{execution}: {}",
                String::from_utf8_lossy(&r.body[..r.body.len().min(200)])
            );
            assert_eq!(
                r.header("content-type"),
                "application/sparql-results+thrift",
                "{execution}"
            );
            bodies.push(r.body);
        }
    })
    .into_iter()
    .filter(|l| l.contains(r#""route":"/{ds}/sparql""#))
    .collect::<Vec<_>>();
    assert_eq!(bodies[0], bodies[1], "the automatic body is the eager one");
    assert_eq!(bodies[2], bodies[1], "the streamed body is the eager one");
    assert_eq!(lines.len(), 3, "{lines:#?}");
    let status = |l: &str| {
        let j: J = serde_json::from_str(l).unwrap();
        j["fields"]["cursor_status"].clone()
    };
    // the automatic and streamed requests ran a cursor to its end, the eager one none
    assert_eq!(status(&lines[0]), "complete", "{}", lines[0]);
    assert_eq!(status(&lines[1]), J::Null, "{}", lines[1]);
    assert_eq!(status(&lines[2]), "complete", "{}", lines[2]);
}

#[tokio::test]
async fn a_stored_query_with_values_runs_eagerly() {
    let s = server();
    auto_scan_integers(&s);
    let definition = serde_json::json!({
        "query": "SELECT ?s ?o WHERE { ?s <urn:p> ?o }",
        "parameters": { "o": { "type": "integer", "required": false } }
    });
    let put = send(
        &s.app,
        Request::put("/$/queries/big/scan")
            .header("content-type", "application/json")
            .body(Body::from(definition.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(put.status, StatusCode::CREATED, "{}", put.text());
    // a run with a value has initial bindings, which rule out every automatic plan
    let bound = get(&s.app, "/big/queries/scan?o=5&format=sparkles&send=10").await;
    assert_eq!(bound.status, StatusCode::OK, "{}", bound.text());
    assert_eq!(bound.json()["meta"]["totalRows"], 1);
    // without one the same query is a plain scan and streams
    let free = get(&s.app, "/big/queries/scan?format=sparkles&send=10").await;
    assert_eq!(free.status, StatusCode::OK, "{}", free.text());
    assert_eq!(free.json()["meta"]["status"], "stopped");
}

#[tokio::test]
async fn a_server_can_default_to_eager_execution() {
    let s = server_with(|st| st.default_execution = sparkles::sparql::ExecutionMode::Eager);
    auto_scan_integers(&s);
    let eager = get(&s.app, &format!("{BIG_SCAN}&format=sparkles&send=10")).await;
    assert_eq!(eager.json()["meta"]["totalRows"], AUTO_SCAN_TEST_ROWS);
    let auto = get(
        &s.app,
        &format!("{BIG_SCAN}&format=sparkles&send=10&execution=auto"),
    )
    .await;
    assert_eq!(auto.json()["meta"]["status"], "stopped");
}

#[tokio::test]
async fn a_slow_steady_reader_completes_a_stream() {
    use futures_util::StreamExt;
    let s = server();
    let ds = s.state.attach("fat", DbType::Mem, None).unwrap();
    // 400 literals of 10 KiB make about 4 MiB of TSV, far more than the buffered response
    // and trivial work for the query
    let payload = "x".repeat(10 << 10);
    let mut data = String::new();
    for i in 0..400 {
        data.push_str(&format!("<urn:big{i}> <urn:p> \"{payload}\" .\n"));
    }
    ds.store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    // The reader takes a chunk every 40 ms, so the transfer outlasts the one-second
    // timeout, but the reader never makes the query wait for as long as the timeout.
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(
                "/fat/sparql?query=SELECT%20%3Fs%20%3Fo%20%7B%3Fs%20%3Curn%3Ap%3E%20%3Fo%7D&format=tsv&timeout=1&execution=streaming",
            )
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let began = std::time::Instant::now();
    let mut body = res.into_body().into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.expect("a steady reader gets the whole answer"));
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        began.elapsed() > Duration::from_millis(1200),
        "the transfer must outlast the timeout, took {:?}",
        began.elapsed()
    );
    assert_eq!(String::from_utf8(bytes).unwrap().lines().count(), 401);
}

#[tokio::test]
async fn a_late_failure_of_a_default_stream_aborts_the_transfer() {
    use futures_util::StreamExt;
    let s = server_with(|st| st.stream_idle_timeout = Duration::from_millis(150));
    auto_scan_wide(&s);
    // A reader that takes nothing for longer than the idle timeout gets a cut-off transfer
    // after a successful status.
    let res = s
        .app
        .clone()
        .oneshot(
            Request::get(format!("{BIG_SCAN}&format=tsv&timeout=5"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "the scan must start within its timeout"
    );
    let mut body = res.into_body().into_data_stream();
    let first = body.next().await.expect("a first chunk").unwrap();
    assert!(first.starts_with(b"?s\t?o\n"));
    tokio::time::sleep(Duration::from_millis(350)).await;
    let mut failed = false;
    while let Some(chunk) = body.next().await {
        if chunk.is_err() {
            failed = true;
            break;
        }
    }
    assert!(
        failed,
        "a stream past its deadline must not end successfully"
    );
}

/// A request that asks for streaming commits its response after the cursor's first
/// batch, so even a small answer arrives as a stream. The same answer under automatic
/// execution is buffered and sent whole (roadmap item 7).
#[tokio::test]
async fn explicit_streaming_commits_after_the_first_batch() {
    let s = server();
    for format in ["json", "xml", "csv", "tsv", "sparkles", "thrift"] {
        let streamed = get(
            &s.app,
            &format!("{ALL}&format={format}&execution=streaming"),
        )
        .await;
        assert_eq!(streamed.status, StatusCode::OK, "{format}");
        assert!(
            streamed.header("content-length").is_empty(),
            "{format}: an explicit stream was buffered"
        );
        let eager = get(&s.app, &format!("{ALL}&format={format}&execution=eager")).await;
        assert_eq!(eager.header("content-length"), eager.body.len().to_string());
        if format != "sparkles" {
            assert_eq!(streamed.body, eager.body, "{format}");
        }
    }
}

/// An explicitly streamed CONSTRUCT commits after its first batch as well, in an RDF
/// format, in a Jena format and in the native graph format. The core test
/// `graph_writers_flush_after_their_first_batch` checks when the writers flush.
#[tokio::test]
async fn explicit_streaming_graphs_commit_after_the_first_batch() {
    let s = server();
    let q = "/ds/sparql?query=CONSTRUCT%20%7B%3Fs%20%3Fp%20%3Fo%7D%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D&execution=streaming";
    for accept in [
        "application/n-triples",
        "application/rdf+thrift",
        "sparkles",
    ] {
        let r = if accept == "sparkles" {
            get(&s.app, &format!("{q}&format=sparkles")).await
        } else {
            get_with(&s.app, q, "accept", accept).await
        };
        assert_eq!(r.status, StatusCode::OK, "{accept}: {}", r.text());
        assert!(
            r.header("content-length").is_empty(),
            "{accept}: an explicit stream was buffered"
        );
    }
}
