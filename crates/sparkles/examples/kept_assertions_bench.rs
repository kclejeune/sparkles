//! Benchmark kept classification with assertions (`assertions: true`) against fresh
//! classification on a persistent `Dataset`, verifying exact taxonomy, consistency,
//! completeness, exclusions and DL-query instance parity on every edit round.

use oxrdfio::RdfFormat;
use sparkles::handles::ontology::OntologyRequest;
use sparkles::handles::ontology::classify::ClassifyRequest;
use sparkles::handles::ontology::dl_query::{DlAnswers, DlQueryRequest};
use sparkles::sparql::QueryOptions;
use sparkles::store::Store;
use sparkles::{Dataset, DatasetOptions};
use sparkles_owl::{Class, ClassExpression};
use std::time::Instant;

const PREFIXES: &str = "PREFIX : <http://example.org/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
";

fn median(vals: &mut [f64]) -> f64 {
    vals.sort_by(f64::total_cmp);
    vals[vals.len() / 2]
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: kept_assertions_bench <path-to-ofn>");
    let text = std::fs::read_to_string(&path).expect("read ontology file");
    let doc = sparkles_owl::ofn_read::parse(&text).expect("parse functional syntax");
    let mut fresh = sparkles_owl::write::counter("b");
    let triples = sparkles_owl::write::ontology_triples(&doc.header, &doc.axioms, &mut fresh);
    let mut ntriples = String::new();
    for t in &triples {
        use std::fmt::Write;
        writeln!(&mut ntriples, "{t} .").unwrap();
    }
    println!(
        "Loaded {path}: {} axioms, {} triples",
        doc.axioms.len(),
        triples.len()
    );

    let req = OntologyRequest::default();
    let opts = QueryOptions::default();
    let fresh_opts = QueryOptions {
        no_cache: true,
        ..QueryOptions::default()
    };

    let configs = [(1usize, false), (4usize, false), (1usize, true)];
    let rounds = 11usize;

    for (threads, el_only) in configs {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(&dir.path().join("db"), Default::default()).expect("open store");
        let ds = Dataset::from_store_with(store, DatasetOptions::default());
        ds.load_str(&ntriples, RdfFormat::NTriples)
            .expect("load triples");

        let creq = ClassifyRequest {
            assertions: true,
            el_only,
            threads,
            ..Default::default()
        };
        let mut dlq =
            DlQueryRequest::new(ClassExpression::Class(Class::new("http://example.org/C1")));
        dlq.el_only = el_only;
        dlq.threads = threads;
        dlq.answers = DlAnswers {
            instances: true,
            ..DlAnswers::none()
        };

        let t_cold = Instant::now();
        let cold = ds.ontology().classify(&req, &creq, &opts).expect("cold");
        let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
        assert!(cold.retained(), "cold run must be retained");

        let mut add_kept = Vec::with_capacity(rounds);
        let mut add_idx = Vec::with_capacity(rounds);
        let mut add_sat = Vec::with_capacity(rounds);
        let mut add_tax = Vec::with_capacity(rounds);
        let mut add_fresh = Vec::with_capacity(rounds);
        let mut del_kept = Vec::with_capacity(rounds);
        let mut del_fresh = Vec::with_capacity(rounds);
        let mut dl_kept = Vec::with_capacity(rounds);
        let mut dl_fresh = Vec::with_capacity(rounds);
        let mut kept_mem = 0usize;
        let mut peak_mem = 0usize;
        let mut fresh_mem = 0usize;
        let mut parity_checks = 0usize;

        for round in 0..rounds {
            let ind = format!(":bench_ind_{round}");
            ds.update(&format!(
                "{PREFIXES} INSERT DATA {{ {ind} a :C10 . {ind} :r :i0 . }}"
            ))
            .expect("insert edit");

            let t0 = Instant::now();
            let k = ds
                .ontology()
                .classify(&req, &creq, &opts)
                .expect("kept add");
            add_kept.push(t0.elapsed().as_secs_f64() * 1000.0);
            add_idx.push(k.classification.stats.index.as_secs_f64() * 1000.0);
            add_sat.push(k.classification.stats.saturation.as_secs_f64() * 1000.0);
            add_tax.push(k.classification.stats.taxonomy.as_secs_f64() * 1000.0);
            kept_mem = k.classification.stats.memory;
            peak_mem = peak_mem.max(k.classification.stats.peak_memory);

            let t1 = Instant::now();
            let f = ds
                .ontology()
                .classify(&req, &creq, &fresh_opts)
                .expect("fresh add");
            add_fresh.push(t1.elapsed().as_secs_f64() * 1000.0);
            fresh_mem = f.classification.stats.memory;

            assert_eq!(k.classification.consistent, f.classification.consistent);
            assert_eq!(k.classification.consistency, f.classification.consistency);
            assert_eq!(k.classification.complete, f.classification.complete);
            assert_eq!(
                k.classification.complete_for_taken,
                f.classification.complete_for_taken
            );
            assert_eq!(k.classification.incomplete, f.classification.incomplete);
            assert_eq!(k.excluded.as_ref(), f.excluded.as_ref());
            assert_eq!(
                k.classification.taxonomy.axioms(),
                f.classification.taxonomy.axioms()
            );
            parity_checks += 1;

            let td0 = Instant::now();
            let dk = ds.ontology().dl_query(&req, &dlq, &opts).expect("dl kept");
            dl_kept.push(td0.elapsed().as_secs_f64() * 1000.0);

            let td1 = Instant::now();
            let df = ds
                .ontology()
                .dl_query(&req, &dlq, &fresh_opts)
                .expect("dl fresh");
            dl_fresh.push(td1.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(dk.instances, df.instances);
            parity_checks += 1;

            ds.update(&format!(
                "{PREFIXES} DELETE DATA {{ {ind} a :C10 . {ind} :r :i0 . }}"
            ))
            .expect("delete edit");

            let t2 = Instant::now();
            let kd = ds
                .ontology()
                .classify(&req, &creq, &opts)
                .expect("kept del");
            del_kept.push(t2.elapsed().as_secs_f64() * 1000.0);

            let t3 = Instant::now();
            let fd = ds
                .ontology()
                .classify(&req, &creq, &fresh_opts)
                .expect("fresh del");
            del_fresh.push(t3.elapsed().as_secs_f64() * 1000.0);

            assert_eq!(kd.classification.consistent, fd.classification.consistent);
            assert_eq!(kd.classification.consistency, fd.classification.consistency);
            assert_eq!(kd.classification.complete, fd.classification.complete);
            assert_eq!(
                kd.classification.complete_for_taken,
                fd.classification.complete_for_taken
            );
            assert_eq!(kd.classification.incomplete, fd.classification.incomplete);
            assert_eq!(kd.excluded.as_ref(), fd.excluded.as_ref());
            assert_eq!(
                kd.classification.taxonomy.axioms(),
                fd.classification.taxonomy.axioms()
            );
            parity_checks += 1;
        }

        let m_ak = median(&mut add_kept);
        let m_ai = median(&mut add_idx);
        let m_as = median(&mut add_sat);
        let m_at = median(&mut add_tax);
        let m_af = median(&mut add_fresh);
        let m_dk = median(&mut del_kept);
        let m_df = median(&mut del_fresh);
        let m_dlk = median(&mut dl_kept);
        let m_dlf = median(&mut dl_fresh);
        println!(
            "threads={threads} el_only={el_only} rounds={rounds} parity=PASS ({parity_checks}/{parity_checks}) | cold={cold_ms:.2}ms | add: kept={m_ak:.2}ms (idx={m_ai:.2} sat={m_as:.2} tax={m_at:.2}) fresh={m_af:.2}ms ({:.2}x) | del: kept={m_dk:.2}ms fresh={m_df:.2}ms ({:.2}x) | dl_instances: kept={m_dlk:.2}ms fresh={m_dlf:.2}ms ({:.2}x) | cls_mem={:.2}MiB cls_peak={:.2}MiB fresh_cls_mem={:.2}MiB",
            m_af / m_ak,
            m_df / m_dk,
            m_dlf / m_dlk,
            kept_mem as f64 / 1_048_576.0,
            peak_mem as f64 / 1_048_576.0,
            fresh_mem as f64 / 1_048_576.0,
        );
    }
}
