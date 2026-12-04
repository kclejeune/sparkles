//! Measures cold OWL classification vs persisted kept-classification reload across a
//! dataset restart (spec F24, roadmap item 1495).
//!
//! Supports either an OWL functional-style input file (`--input FILE`) or a deterministic
//! SNOMED-CT-scale synthetic EL ontology (`--synthetic-snomed N`). Prints one JSON report
//! with per-round timings, medians, speedup ratios, persisted file size and exact parity
//! checks between the cold and reloaded taxonomies.

use serde_json::json;
use sparkles::Dataset;
use sparkles::handles::ontology::OntologyRequest;
use sparkles::handles::ontology::classify::ClassifyRequest;
use sparkles::handles::ontology::kept::{KeptAxiomQuery, KeptQuery, Part, Status};
use sparkles::owl::{Axiom, Class, ClassExpression, ObjectProperty, ofn_read, write};
use sparkles::sparql::QueryOptions;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

struct Args {
    input: Option<PathBuf>,
    synthetic_snomed: Option<usize>,
    workdir: PathBuf,
    threads: usize,
    rounds: usize,
    el_only: bool,
}

fn parse_args() -> Args {
    let mut input = None;
    let mut synthetic_snomed = None;
    let mut workdir = None;
    let mut threads = 8usize;
    let mut rounds = 5usize;
    let mut el_only = false;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--input" => input = Some(PathBuf::from(it.next().expect("--input value"))),
            "--synthetic-snomed" => {
                synthetic_snomed = Some(
                    it.next()
                        .expect("--synthetic-snomed count")
                        .parse()
                        .expect("integer count"),
                );
            }
            "--workdir" => workdir = Some(PathBuf::from(it.next().expect("--workdir value"))),
            "--threads" => {
                threads = it
                    .next()
                    .expect("--threads value")
                    .parse()
                    .expect("integer threads");
            }
            "--rounds" => {
                rounds = it
                    .next()
                    .expect("--rounds value")
                    .parse()
                    .expect("integer rounds");
            }
            "--el-only" => el_only = true,
            other => panic!("unknown argument: {other}"),
        }
    }
    if input.is_none() && synthetic_snomed.is_none() {
        panic!("specify --input FILE or --synthetic-snomed N");
    }
    Args {
        input,
        synthetic_snomed,
        workdir: workdir.expect("specify --workdir DIR"),
        threads,
        rounds,
        el_only,
    }
}

/// Build a deterministic SNOMED-CT-scale EL ontology with `n` named classes, multi-level
/// subsumption hierarchy, equivalence pairs, and existential role restrictions.
fn generate_synthetic_snomed(n: usize) -> Vec<Axiom> {
    let mut axioms = Vec::with_capacity(n * 2 + 16);
    let r_part = ObjectProperty::new("http://snomed.info/id/363698007");
    let r_assoc = ObjectProperty::new("http://snomed.info/id/116676008");
    let r_method = ObjectProperty::new("http://snomed.info/id/260686004");
    for p in [&r_part, &r_assoc, &r_method] {
        axioms.push(Axiom::declaration(sparkles::owl::Entity::ObjectProperty(
            p.clone(),
        )));
    }
    let root = Class::new("http://snomed.info/id/138875005");
    axioms.push(Axiom::declaration(sparkles::owl::Entity::Class(
        root.clone(),
    )));
    let cls = |i: usize| Class::new(format!("http://snomed.info/id/{}", 100_000_000 + i));
    for i in 0..n {
        let c = cls(i);
        axioms.push(Axiom::declaration(sparkles::owl::Entity::Class(c.clone())));
        let parent = if i < 16 {
            root.clone()
        } else {
            cls((i - 1) / 4)
        };
        if i % 5 == 0 && i >= 16 {
            let filler = cls(i % 1024);
            let role = match i % 3 {
                0 => r_part.clone(),
                1 => r_assoc.clone(),
                _ => r_method.clone(),
            };
            axioms.push(Axiom::equivalent_classes([
                ClassExpression::Class(c),
                ClassExpression::and([
                    ClassExpression::Class(parent),
                    ClassExpression::some(role, ClassExpression::Class(filler)),
                ]),
            ]));
        } else {
            axioms.push(Axiom::sub_class_of(c, parent));
        }
    }
    axioms
}

fn load_axioms_into_db(db_dir: &Path, axioms: &[Axiom]) -> usize {
    if db_dir.exists() {
        std::fs::remove_dir_all(db_dir).unwrap();
    }
    let nt_path = db_dir.with_extension("nt");
    if let Some(parent) = nt_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    {
        let file = std::fs::File::create(&nt_path).unwrap();
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let mut fresh = write::counter("b");
        for ax in axioms {
            for t in write::axiom_triples(ax, &mut fresh) {
                writeln!(w, "{t} .").unwrap();
            }
        }
        w.flush().unwrap();
    }
    let ds = Dataset::open(db_dir).unwrap();
    let quad_count = ds.load_file(&nt_path).unwrap() as usize;
    let _ = std::fs::remove_file(&nt_path);
    quad_count
}

fn median(vals: &[f64]) -> f64 {
    let mut v = vals.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let mid = v.len() / 2;
    if v.len() % 2 == 1 {
        v[mid]
    } else {
        (v[mid - 1] + v[mid]) / 2.0
    }
}

fn max_rss_kib() -> u64 {
    #[cfg(unix)]
    // SAFETY: `libc::rusage` is a plain C struct valid when zero-initialized, and `&mut usage`
    // is a valid writable pointer for `getrusage(RUSAGE_SELF, ...)`.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) == 0 {
            return usage.ru_maxrss as u64;
        }
    }
    0
}

fn main() {
    let args = parse_args();
    let label = if let Some(path) = &args.input {
        path.file_name().unwrap().to_string_lossy().into_owned()
    } else {
        format!("synthetic-snomed-{}", args.synthetic_snomed.unwrap())
    };

    let t_parse = Instant::now();
    let axioms: Vec<Axiom> = if let Some(path) = &args.input {
        let text = std::fs::read_to_string(path).expect("read ontology file");
        let parsed = ofn_read::parse_with(&text, ofn_read::Options { skip_rules: true })
            .expect("parse OFN ontology");
        parsed.axioms
    } else {
        generate_synthetic_snomed(args.synthetic_snomed.unwrap())
    };
    let parse_ms = t_parse.elapsed().as_secs_f64() * 1000.0;
    let axiom_count = axioms.len();

    let db_dir = args.workdir.join(format!("db-{label}"));
    let t_load = Instant::now();
    let quad_count = load_axioms_into_db(&db_dir, &axioms);
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    drop(axioms);

    let req = OntologyRequest::default();
    let c_req = ClassifyRequest {
        assertions: false,
        threads: args.threads,
        el_only: args.el_only,
        ..Default::default()
    };
    let opts = QueryOptions::default();
    let kept_dir = db_dir.join("kept-classification");
    let slot_file = kept_dir.join(if args.el_only {
        "terminology-el-only.bin"
    } else {
        "terminology-default.bin"
    });

    let mut cold_total_ms = Vec::with_capacity(args.rounds);
    let mut cold_classify_stage_ms = Vec::with_capacity(args.rounds);
    let mut reload_kept_ms = Vec::with_capacity(args.rounds);
    let mut reload_classify_ms = Vec::with_capacity(args.rounds);
    let mut file_bytes = 0u64;
    let mut class_count = 0usize;
    let mut node_count = 0usize;
    let mut unsatisfiable_count = 0usize;
    let mut content_fp = String::new();
    let mut parity_ok = true;

    for round in 0..args.rounds {
        // Remove persisted classification so the cold arm runs completely cold.
        if kept_dir.exists() {
            std::fs::remove_dir_all(&kept_dir).unwrap();
        }
        let (cold_taxonomy, cold_fp, cold_result_id, cold_axioms_total, c_total, c_stage) = {
            let ds = Dataset::open(&db_dir).unwrap();
            let h = ds.ontology();
            let t0 = Instant::now();
            let c = h.classify(&req, &c_req, &opts).unwrap();
            let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
            assert!(!c.reused, "cold run must not reuse");
            assert!(c.retained(), "cold run must be retained");
            let st = &c.classification.stats;
            let stage_ms =
                (st.index + st.saturation + st.taxonomy + st.coverage).as_secs_f64() * 1000.0;
            let kept = h
                .kept_classification(
                    &req,
                    &KeptQuery {
                        part: Part::Status,
                        el_only: args.el_only,
                        ..Default::default()
                    },
                    &opts,
                )
                .unwrap();
            let meta = kept.result.expect("available kept metadata");
            let ax = h
                .kept_axioms(
                    &req,
                    &KeptAxiomQuery {
                        el_only: args.el_only,
                        limit: 1,
                        ..Default::default()
                    },
                    &opts,
                )
                .unwrap();
            class_count = c.classification.taxonomy.classes().count();
            node_count = c.classification.taxonomy.nodes().len();
            unsatisfiable_count = c.classification.taxonomy.unsatisfiable().count();
            (
                c.classification.taxonomy.clone(),
                meta.content_fingerprint,
                meta.result_id,
                ax.total.unwrap(),
                elapsed,
                stage_ms,
            )
        };
        file_bytes = std::fs::metadata(&slot_file)
            .expect("persisted kept file must exist")
            .len();
        content_fp = cold_fp.clone();
        cold_total_ms.push(c_total);
        cold_classify_stage_ms.push(c_stage);

        // Reload arm 1: first kept_classification read after reopening Dataset.
        let r_kept_ms = {
            let ds = Dataset::open(&db_dir).unwrap();
            let h = ds.ontology();
            let t0 = Instant::now();
            let kept = h
                .kept_classification(
                    &req,
                    &KeptQuery {
                        part: Part::Status,
                        el_only: args.el_only,
                        ..Default::default()
                    },
                    &opts,
                )
                .unwrap();
            let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(kept.status, Status::Available);
            let meta = kept.result.unwrap();
            if meta.result_id != cold_result_id || meta.content_fingerprint != cold_fp {
                parity_ok = false;
            }
            let ax = h
                .kept_axioms(
                    &req,
                    &KeptAxiomQuery {
                        el_only: args.el_only,
                        limit: 1,
                        ..Default::default()
                    },
                    &opts,
                )
                .unwrap();
            if ax.total != Some(cold_axioms_total) {
                parity_ok = false;
            }
            elapsed
        };
        reload_kept_ms.push(r_kept_ms);

        // Reload arm 2: first classify() call after reopening Dataset (reused = true).
        let r_cls_ms = {
            let ds = Dataset::open(&db_dir).unwrap();
            let h = ds.ontology();
            let t0 = Instant::now();
            let c = h.classify(&req, &c_req, &opts).unwrap();
            let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
            assert!(c.reused, "round {round}: classify after restart must reuse");
            if c.classification.taxonomy != cold_taxonomy {
                parity_ok = false;
            }
            elapsed
        };
        reload_classify_ms.push(r_cls_ms);
    }

    assert!(
        parity_ok,
        "cold and reloaded taxonomies must match identically"
    );

    let med_cold_total = median(&cold_total_ms);
    let med_cold_stage = median(&cold_classify_stage_ms);
    let med_reload_kept = median(&reload_kept_ms);
    let med_reload_classify = median(&reload_classify_ms);

    let report = json!({
        "label": label,
        "threads": args.threads,
        "elOnly": args.el_only,
        "rounds": args.rounds,
        "axioms": axiom_count,
        "quads": quad_count,
        "classes": class_count,
        "nodes": node_count,
        "unsatisfiable": unsatisfiable_count,
        "contentFingerprint": content_fp,
        "persistedBytes": file_bytes,
        "parseMs": parse_ms,
        "loadMs": load_ms,
        "coldTotalMs": cold_total_ms,
        "coldStageMs": cold_classify_stage_ms,
        "reloadKeptMs": reload_kept_ms,
        "reloadClassifyMs": reload_classify_ms,
        "medianColdTotalMs": med_cold_total,
        "medianColdStageMs": med_cold_stage,
        "medianReloadKeptMs": med_reload_kept,
        "medianReloadClassifyMs": med_reload_classify,
        "speedupTotalVsReloadKept": med_cold_total / med_reload_kept,
        "speedupStageVsReloadKept": med_cold_stage / med_reload_kept,
        "speedupTotalVsReloadClassify": med_cold_total / med_reload_classify,
        "maxRssKib": max_rss_kib(),
        "parityOk": parity_ok,
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());

    // Clean up temporary benchmark database directory.
    let _ = std::fs::remove_dir_all(&db_dir);
}
