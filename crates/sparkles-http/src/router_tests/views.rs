use super::*;

#[test]
fn live_one_off_provenance_reports_its_progress() {
    use sparkles::sparql::{QueryOptions, QueryPhase, QueryTelemetry};
    use sparkles_runtime::http::params::Params;
    let s = server();
    let ds = s.state.get("ds").unwrap();
    let insert: String = (0..600)
        .map(|n| format!("<urn:s{n}> <urn:progress> {n} . "))
        .collect();
    ds.dataset
        .update(&format!("INSERT DATA {{ {insert} }}"))
        .unwrap();
    let telemetry = Arc::new(QueryTelemetry::new());
    let options = QueryOptions {
        telemetry: Some(telemetry.clone()),
        ..Default::default()
    };
    let params = Params(vec![("provenance".into(), "why".into())]);
    let run = |limit| {
        crate::live::provenance::query(
            &s.state,
            &ds,
            "SELECT ?s WHERE { ?s <urn:progress> ?n }",
            &options,
            &params,
            limit,
        )
    };
    assert!(run(None).is_ok());
    assert_eq!(telemetry.phase(), QueryPhase::Streaming);
    assert_eq!(telemetry.rows_emitted(), 600);
    assert!(telemetry.memory_bytes() > 0);
    // A refused response keeps the counters of its last report.
    assert!(run(Some(100_000)).is_err());
    assert_eq!(telemetry.phase(), QueryPhase::Streaming);
    assert!(telemetry.rows_emitted() < 600);
}
