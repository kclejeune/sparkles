use super::*;

#[test]
fn request_ids() {
    assert!(valid_request_id(b"abc-123"));
    assert!(valid_request_id(b"a.b_c:d"));
    assert!(!valid_request_id(b""));
    assert!(!valid_request_id(b"has space"));
    assert!(!valid_request_id("é".as_bytes()));
    assert!(valid_request_id(&[b'a'; 128]));
    assert!(!valid_request_id(&[b'a'; 129]));
    let (a, b) = (new_request_id(), new_request_id());
    assert_ne!(a, b);
    assert!(valid_request_id(a.as_bytes()));
    assert_eq!(a.len(), 21);
    assert!(a < b, "{a} {b}");
}

#[test]
fn histogram_buckets() {
    let h = Histogram::default();
    h.observe(Duration::from_micros(500));
    h.observe(Duration::from_millis(1));
    h.observe(Duration::from_millis(3));
    h.observe(Duration::from_secs(400));
    let c = h.cumulative();
    assert_eq!(c[0], 2); // le=0.001 is inclusive
    assert_eq!(c[2], 3);
    assert_eq!(c[15], 3);
    assert_eq!(c[16], 4);
}

#[test]
fn dataset_labels_are_capped() {
    let m = Metrics::new(true, 2);
    assert_eq!(m.series(Some("a")).0, "a");
    assert_eq!(m.series(None).0, NONE);
    assert_eq!(m.series(Some("b")).0, "b");
    assert_eq!(m.series(Some("c")).0, OTHER);
    assert_eq!(m.series(Some("a")).0, "a");
    m.forget("a");
    assert_eq!(m.series(Some("c")).0, "c");
}

#[test]
fn concurrent_dataset_labels_share_the_cap_and_keep_every_byte() {
    for cap in [0, 3] {
        let metrics = Metrics::new(true, cap);
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for worker in 0..8 {
                let (m, start) = (&metrics, &barrier);
                scope.spawn(move || {
                    start.wait();
                    for n in 0..128 {
                        let name = format!("d{worker}_{n}");
                        m.add_response_bytes(Some(&name), Op::Query, 1);
                    }
                });
            }
        });
        assert_eq!(metrics.dataset_label(None), NONE);
        assert_eq!(metrics.dataset_label(Some("$spoof")), OTHER);
        assert_eq!(metrics.named_dataset_count(), cap);
        let all = metrics.datasets.read();
        assert_eq!(all.len(), cap + 2);
        let bytes = |m: &DsMetrics| {
            m.ops[Op::Query.index()]
                .response_bytes
                .load(Ordering::Relaxed)
        };
        assert_eq!(bytes(&all[OTHER]), 1024 - cap as u64);
        assert_eq!(all.values().map(|m| bytes(m)).sum::<u64>(), 1024);
    }
}

#[test]
fn a_rename_carries_the_series_over() {
    let m = Metrics::new(true, 10);
    let a = m.series(Some("a")).1;
    m.rename("a", "b");
    assert!(Arc::ptr_eq(&a, &m.series(Some("b")).1));
    assert!(!Arc::ptr_eq(&a, &m.series(Some("a")).1));
}

#[test]
fn algo_view_cache_metrics_fallback_emits_all_six_families() {
    assert!(
        ALGO_VIEW_METRICS.get().is_none(),
        "sparkles-runtime unit test should run before sparkles-http registers its renderer"
    );
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(
        dir.path(),
        sparkles::store::StoreOptions::default(),
        Duration::from_secs(30),
    )
    .unwrap();
    let out = render_prometheus(&st);
    for (name, kind) in [
        ("sparkles_algo_view_cache_entries", "gauge"),
        ("sparkles_algo_view_cache_bytes", "gauge"),
        ("sparkles_algo_view_cache_hits_total", "counter"),
        ("sparkles_algo_view_cache_misses_total", "counter"),
        ("sparkles_algo_view_cache_joins_total", "counter"),
        ("sparkles_algo_view_cache_refused_total", "counter"),
    ] {
        assert!(
            out.contains(&format!("# HELP {name} ")),
            "missing HELP for {name}"
        );
        assert!(
            out.contains(&format!("# TYPE {name} {kind}\n")),
            "missing TYPE for {name}"
        );
        assert!(
            out.contains(&format!("{name} 0\n")),
            "missing zero series for {name}"
        );
    }
}
