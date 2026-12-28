use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::{CursorOptions, QueryOptions, query_cursor};
use sparkles_core::store::{Store, StoreOptions};
use std::fmt::Write;
use std::time::Instant;

#[test]
#[ignore = "local compound path microbenchmark"]
fn selective_paths() {
    let store = Store::in_memory(StoreOptions::default());
    let mut triples = String::new();
    for i in 0..20000 {
        writeln!(
            triples,
            "<urn:s{i}> <urn:p> <urn:m{i}> .\n<urn:m{i}> <urn:q> <urn:o{i}> ."
        )
        .unwrap();
    }
    store
        .load(&[Source::from_bytes(
            triples.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    for (name, q) in [
        ("select", "SELECT ?o { <urn:s0> (<urn:p>/<urn:q>)+ ?o }"),
        ("reverse", "SELECT ?s { ?s (<urn:p>/<urn:q>)+ <urn:o0> }"),
        ("ask", "ASK { <urn:s0> (<urn:p>/<urn:q>)+ <urn:o0> }"),
        ("limit", "SELECT ?s ?o { ?s (<urn:p>/<urn:q>)+ ?o } LIMIT 1"),
        ("simple", "SELECT ?o { <urn:s0> <urn:p>+ ?o }"),
        ("join", "SELECT ?o { <urn:s0> <urn:p> ?m . ?m <urn:q> ?o }"),
    ] {
        let mut samples = vec![];
        for i in 0..12 {
            let start = Instant::now();
            let r = query_cursor(store.snapshot(), q, &opts, &CursorOptions::default())
                .unwrap()
                .collect()
                .unwrap();
            let us = start.elapsed().as_nanos() as f64 / 1000.;
            if name == "ask" {
                assert!(r.boolean);
            } else {
                assert_eq!(r.len(), 1);
            }
            if i >= 3 {
                samples.push(us);
            }
        }
        samples.sort_by(f64::total_cmp);
        println!("{name} median_us={} {samples:?}", samples[4]);
    }
}
