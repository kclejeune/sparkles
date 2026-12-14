//! Classifies an ontology file with the OWL 2 EL classifier, for the comparison with a
//! reference reasoner and the measurements of `docs/benchmarks/el-classification`.
//!
//! ```text
//! el_classify [--iri-mode strict|lenient] [--task classification|consistency|realization] [--el-only] [--threads N] [--expansion cautious|eager] [--max-memory BYTES] [--horn-memory BYTES] [--dl-work N] [--no-coverage] [--coverage-work N] [--dl-attempt-work N] [--dl-attempt-width N] [--ofn-out FILE] [--taxonomy FILE] [--realization FILE] [--output FILE] [--repeat N] [--heap] [--owned] INPUT
//! ```
//!
//! INPUT is functional-style syntax (`.ofn`, or any file that starts with `Prefix(` or
//! `Ontology(`), OWL/XML (`.owx`), RDF/XML (`.owl`, `.rdf`), Turtle (`.ttl`) or N-Triples (`.nt`).
//! `--ofn-out` writes the axioms read as functional-style syntax, which ELK reads, so
//! that both reasoners classify the same axioms. `--taxonomy` writes the taxonomy as
//! lines `EQ c1 c2 …` for each nonempty node, including singletons and `SUB c d` for each direct
//! subsumption between the first classes of two nodes, sorted. A JSON line on standard
//! output gives the counts, the times of each step and the peak resident memory.
//! The classification reads the axioms in place, as the server's does from an open
//! ontology, and `--owned` gives them to a classifier that keeps its own copy instead.
//! `--heap` also counts the bytes allocated, which slows the run, and reports the most
//! that the last run's classification held at once beyond the axioms read, for the
//! comparison with the classifier's estimate. `classifyMs` includes the modules' pass of a
//! run that leaves axioms out (`coverageMs`), and `--no-coverage` turns that pass off for a
//! comparison with a profile reasoner such as ELK, which reports no such pass.

#![recursion_limit = "256"]

use oxrdf::Triple;
use oxrdfio::{RdfFormat, RdfParser};
use sparkles_owl::classify::{
    Classifier, Expansion, Gap, Limits, Realization, Saturation, logical,
};
use sparkles_owl::{Axiom, Class, IriMode, NamedIndividual, ofn, ofn_read, owx, read};
use std::alloc::{GlobalAlloc, Layout};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Instant;

// the server's allocator, so that the times and the resident memory are the server's,
// with a count of the bytes held that `--heap` turns on
#[global_allocator]
static GLOBAL: Counting = Counting;

struct Counting;
static COUNT: AtomicBool = AtomicBool::new(false);
static HELD: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

fn count(n: isize) {
    if COUNT.load(Ordering::Relaxed) {
        let now = HELD.fetch_add(n, Ordering::Relaxed) + n;
        PEAK.fetch_max(now, Ordering::Relaxed);
    }
}

// SAFETY: every call goes to mimalloc unchanged; the count only reads the layouts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count(l.size() as isize);
        // SAFETY: caller upholds `GlobalAlloc::alloc` layout preconditions.
        unsafe { sparkles_alloc::Mimalloc.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        count(l.size() as isize);
        // SAFETY: caller upholds `GlobalAlloc::alloc_zeroed` layout preconditions.
        unsafe { sparkles_alloc::Mimalloc.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count(-(l.size() as isize));
        // SAFETY: caller upholds `GlobalAlloc::dealloc` preconditions (`p` from `Mimalloc` with `l`).
        unsafe { sparkles_alloc::Mimalloc.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        count(size as isize - l.size() as isize);
        // SAFETY: caller upholds `GlobalAlloc::realloc` preconditions (`p` from `Mimalloc` with `l`).
        unsafe { sparkles_alloc::Mimalloc.realloc(p, l, size) }
    }
}

fn peak_rss_kib() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    s.lines()
        .find(|l| l.starts_with("VmHWM:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Task {
    Classification,
    Consistency,
    Realization,
}

impl Task {
    fn as_str(self) -> &'static str {
        match self {
            Task::Classification => "classification",
            Task::Consistency => "consistency",
            Task::Realization => "realization",
        }
    }
}

fn signature_individuals(axioms: &[Axiom]) -> Vec<NamedIndividual> {
    let mut inds = std::collections::BTreeSet::new();
    for ax in axioms {
        sparkles_owl::model::Signature::visit_classes_and_individuals(
            &ax.kind,
            &mut |_| {},
            &mut |i| {
                inds.insert(i.clone());
            },
        );
    }
    inds.into_iter().collect()
}

fn realization_lines(
    real: &Realization,
    out: &sparkles_owl::classify::Classification,
    sig_inds: &[NamedIndividual],
) -> (Vec<String>, usize, usize) {
    let mut all_inds: std::collections::BTreeSet<&str> =
        sig_inds.iter().map(|i| i.as_str()).collect();
    for (i, _) in &real.types {
        all_inds.insert(i.as_str());
    }
    let ind_count = all_inds.len();
    if !real.consistent || !out.consistent {
        let mut lines = Vec::with_capacity(ind_count + 1);
        lines.push("INCONSISTENT".to_owned());
        for i in all_inds {
            lines.push(format!("IND {i}"));
        }
        return (lines, ind_count, 0);
    }
    let mut top_classes: Vec<&str> = out
        .taxonomy
        .top()
        .classes
        .iter()
        .map(Class::as_str)
        .collect();
    top_classes.push(sparkles_owl::vocab::OWL_THING);
    top_classes.sort_unstable();
    top_classes.dedup();
    let by_ind: std::collections::BTreeMap<&str, &[Class]> = real
        .types
        .iter()
        .map(|(i, cs)| (i.as_str(), cs.as_slice()))
        .collect();
    let mut lines = Vec::new();
    let mut assertions = 0usize;
    for ind in all_inds {
        lines.push(format!("IND {ind}"));
        if let Some(cs) = by_ind.get(ind) {
            for c in *cs {
                if c.as_str() != sparkles_owl::vocab::OWL_NOTHING {
                    lines.push(format!("TYPE {ind} {}", c.as_str()));
                    assertions += 1;
                }
            }
        } else {
            for c in &top_classes {
                lines.push(format!("TYPE {ind} {c}"));
                assertions += 1;
            }
        }
    }
    lines.sort();
    (lines, ind_count, assertions)
}

/// The SWRL rules that leave the answer open. A rule only adds consequences, so an
/// ontology that is inconsistent without its rules is inconsistent with them, and its
/// answer needs none of them.
fn open_rules(out: &sparkles_owl::classify::Classification, rules: usize) -> usize {
    if out.consistency == sparkles_owl::classify::Consistency::Inconsistent {
        0
    } else {
        rules
    }
}

fn consistency_verdict(out: &sparkles_owl::classify::Classification, rules: usize) -> &'static str {
    if open_rules(out, rules) > 0 {
        return "unknown";
    }
    match out.consistency {
        sparkles_owl::classify::Consistency::Consistent => "consistent",
        sparkles_owl::classify::Consistency::Inconsistent => "inconsistent",
        sparkles_owl::classify::Consistency::Unknown => "unknown",
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut task = Task::Classification;
    let mut threads = 0usize;
    let mut ofn_out = None;
    let mut tax_out = None;
    let mut real_out = None;
    let mut generic_out = None;
    let mut repeat = 1usize;
    let mut heap = false;
    let mut el_only = false;
    let mut owned = false;
    let mut expansion = Expansion::Cautious;
    let mut max_memory = None;
    let mut horn_memory = None;
    let mut dl_work: Option<usize> = None;
    let mut coverage_work: Option<usize> = None;
    let mut coverage = true;
    let mut dl_attempt_work: Option<usize> = None;
    let mut dl_attempt_width: Option<usize> = None;
    let mut iri_mode = None;
    let mut input = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--iri-mode" => iri_mode = Some(args.next().unwrap_or_default()),
            _ if a.starts_with("--iri-mode=") => {
                iri_mode = Some(a["--iri-mode=".len()..].to_owned())
            }
            "--task" => {
                task = match args.next().as_deref() {
                    Some("classification") => Task::Classification,
                    Some("consistency") => Task::Consistency,
                    Some("realization") => Task::Realization,
                    _ => panic!("--task takes classification, consistency or realization"),
                };
            }
            "--threads" => threads = args.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--ofn-out" => ofn_out = args.next(),
            "--taxonomy" => tax_out = args.next(),
            "--realization" => real_out = args.next(),
            "--output" => generic_out = args.next(),
            "--repeat" => repeat = args.next().and_then(|v| v.parse().ok()).unwrap_or(1),
            "--heap" => heap = true,
            "--owned" => owned = true,
            "--el-only" => el_only = true,
            "--eager" => expansion = Expansion::Eager,
            "--expansion" => {
                expansion = match args.next().as_deref() {
                    Some("cautious") => Expansion::Cautious,
                    Some("eager") => Expansion::Eager,
                    _ => panic!("--expansion takes cautious or eager"),
                };
            }
            "--max-memory" => {
                max_memory = Some(
                    args.next()
                        .and_then(|v| v.parse().ok())
                        .expect("--max-memory BYTES"),
                );
            }
            "--horn-memory" => {
                horn_memory = Some(
                    args.next()
                        .and_then(|v| v.parse().ok())
                        .expect("--horn-memory BYTES"),
                );
            }
            "--dl-work" => dl_work = args.next().and_then(|v| v.parse().ok()),
            "--no-coverage" => coverage = false,
            "--coverage-work" => coverage_work = args.next().and_then(|v| v.parse().ok()),
            "--dl-attempt-work" => dl_attempt_work = args.next().and_then(|v| v.parse().ok()),
            "--dl-attempt-width" => dl_attempt_width = args.next().and_then(|v| v.parse().ok()),
            "--" => {
                if let Some(path) = args.last() {
                    input = Some(path);
                }
                break;
            }
            _ if a.starts_with('-') => panic!("unknown option {a}"),
            _ => input = Some(a),
        }
    }
    let iri_mode: IriMode = iri_mode
        .or_else(|| std::env::var_os("SPARKLES_IRI_MODE").map(|s| s.to_string_lossy().into_owned()))
        .as_deref()
        .unwrap_or("strict")
        .parse()
        .unwrap_or_else(|e| {
            eprintln!("--iri-mode / SPARKLES_IRI_MODE: {e}");
            std::process::exit(2);
        });
    let Some(input) = input else {
        eprintln!(
            "usage: el_classify [--iri-mode strict|lenient] [--task classification|consistency|realization] [--threads N] [--expansion cautious|eager] [--max-memory BYTES] [--horn-memory BYTES] [--dl-work N] [--dl-attempt-work N] [--dl-attempt-width N] [--el-only] [--eager] [--ofn-out FILE] [--taxonomy FILE] [--realization FILE] [--output FILE] [--] INPUT"
        );
        std::process::exit(2);
    };
    let mut cons_out = None;
    if let Some(path) = generic_out {
        match task {
            Task::Classification => {
                if tax_out.is_none() {
                    tax_out = Some(path);
                }
            }
            Task::Consistency => cons_out = Some(path),
            Task::Realization => {
                if real_out.is_none() {
                    real_out = Some(path);
                }
            }
        }
    }
    let t = Instant::now();
    // the SWRL rules the reader passes over, which the run leaves out
    let mut rules = 0usize;
    let bytes = std::fs::read(&input).expect("read input");
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).to_string();
    let functional = input.ends_with(".ofn")
        || head.trim_start().starts_with("Prefix(")
        || head.trim_start().starts_with("Ontology(");
    let (axioms, header): (Vec<Axiom>, sparkles_owl::Header) = if functional {
        let text = String::from_utf8(bytes).expect("UTF-8");
        let parse_threads = if threads == 0 {
            std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(1)
        } else {
            threads
        };
        let doc = ofn_read::parse_parallel_with_options(
            &text,
            parse_threads,
            ofn_read::ParseOptions {
                iri_mode,
                skip_annotations: ofn_out.is_none(),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("{input}: {e}"));
        rules = doc.rules;
        (doc.axioms, doc.header)
    } else if input.ends_with(".owx") {
        let doc = owx::parse_with_options(std::str::from_utf8(&bytes).expect("UTF-8"), iri_mode)
            .unwrap_or_else(|e| panic!("{input}: {e}"));
        (doc.axioms, doc.header)
    } else {
        let format = if input.ends_with(".ttl") {
            RdfFormat::Turtle
        } else if input.ends_with(".nt") {
            RdfFormat::NTriples
        } else {
            RdfFormat::RdfXml
        };
        let mut triples = Vec::new();
        for q in RdfParser::from_format(format).lenient().for_slice(&bytes) {
            let q = q.unwrap_or_else(|e| panic!("{input}: {e}"));
            triples.push(Triple::new(q.subject, q.predicate, q.object));
        }
        drop(bytes);
        let o = read::read_graph(triples, read::ReadOptions::default());
        let h = o.header.clone();
        (o.axioms.into_keys().collect(), h)
    };
    let read_ms = t.elapsed().as_secs_f64() * 1000.0;
    if let Some(path) = &ofn_out {
        let r = ofn::Renderer::default();
        let logical: Vec<&Axiom> = axioms
            .iter()
            .filter(|a| a.axiom_type() != sparkles_owl::AxiomType::AnnotationAssertion)
            .collect();
        std::fs::write(path, ofn::document(&r, &header, logical.iter().copied()))
            .expect("write OFN");
    }
    let rss_read = peak_rss_kib();
    let limits = Limits {
        threads,
        el_only,
        expansion,
        max_memory,
        horn_memory,
        dl_work,
        coverage,
        coverage_work,
        dl_attempt_work,
        dl_attempt_width,
        ..Limits::default()
    };
    let want_realization = task == Task::Realization || real_out.is_some();
    let sig_inds = if want_realization {
        signature_individuals(&axioms)
    } else {
        Vec::new()
    };
    let mut times = Vec::new();
    let mut add_times = Vec::new();
    let mut realize_times = Vec::new();
    let mut total_reason_times = Vec::new();
    let mut out = None;
    let mut real_ans: Option<Realization> = None;
    let mut k: Option<Classifier> = None;
    let mut sat: Option<Saturation> = None;
    for _ in 0..repeat {
        // the previous run's classifier and answer go first, so that the peak resident
        // memory is that of one run
        drop(out.take());
        drop(real_ans.take());
        drop(k.take());
        drop(sat.take());
        if heap {
            HELD.store(0, Ordering::Relaxed);
            PEAK.store(0, Ordering::Relaxed);
            COUNT.store(true, Ordering::Relaxed);
        }
        let t = Instant::now();
        let o = if owned {
            let mut c = Classifier::of(&axioms);
            add_times.push(t.elapsed().as_secs_f64() * 1000.0);
            let o = c.classify(&limits).expect("classify");
            k = Some(c);
            o
        } else {
            let kinds: Vec<_> = axioms
                .iter()
                .map(|a| &a.kind)
                .filter(|k| logical(k))
                .collect();
            add_times.push(t.elapsed().as_secs_f64() * 1000.0);
            let mut s = Saturation::new();
            let o = s.classify(&kinds, None, &limits).expect("classify");
            sat = Some(s);
            o
        };
        let classify_ms = t.elapsed().as_secs_f64() * 1000.0;
        times.push(classify_ms);
        if want_realization {
            let rt = Instant::now();
            let r = match (&k, &sat) {
                (Some(c), _) => c.realization(),
                (_, Some(s)) => s.realization(),
                _ => None,
            }
            .unwrap_or(Realization {
                consistent: o.consistent,
                types: Vec::new(),
            });
            let r_ms = rt.elapsed().as_secs_f64() * 1000.0;
            realize_times.push(r_ms);
            total_reason_times.push(classify_ms + r_ms);
            real_ans = Some(r);
        }
        COUNT.store(false, Ordering::Relaxed);
        out = Some(o);
    }
    let out = out.expect("one run");
    let excluded = match (&k, &sat) {
        (Some(k), _) => k.excluded(),
        (_, Some(s)) => s.excluded().to_vec(),
        _ => Vec::new(),
    };
    // the axioms left out, on standard error, when EL_CLASSIFY_EXCLUDED is set
    if std::env::var_os("EL_CLASSIFY_EXCLUDED").is_some() {
        for e in &excluded {
            eprintln!("excluded {:?}: {:?}", e.gap, e.axiom);
        }
    }
    let mut write_ms: Option<f64> = None;
    if let Some(path) = &tax_out {
        let wt = Instant::now();
        let t = &out.taxonomy;
        let mut lines: Vec<String> = Vec::new();
        for n in t.nodes() {
            if !n.classes.is_empty() {
                let names: Vec<&str> = n.classes.iter().map(|c| c.as_str()).collect();
                lines.push(format!("EQ {}", names.join(" ")));
            }
            if let Some(first) = n.classes.first() {
                for &p in &n.parents {
                    lines.push(format!(
                        "SUB {} {}",
                        first.as_str(),
                        t.node(p).classes[0].as_str()
                    ));
                }
            }
        }
        lines.sort();
        let mut f = std::fs::File::create(path).expect("taxonomy file");
        for l in lines {
            writeln!(f, "{l}").expect("write taxonomy");
        }
        write_ms = Some(write_ms.unwrap_or(0.0) + wt.elapsed().as_secs_f64() * 1000.0);
    }
    let mut real_meta: Option<(usize, usize)> = None;
    if want_realization {
        let wt = Instant::now();
        let real = real_ans.as_ref().expect("realization");
        let (lines, ind_count, assertions) = realization_lines(real, &out, &sig_inds);
        real_meta = Some((ind_count, assertions));
        if let Some(path) = &real_out {
            let mut f = std::fs::File::create(path).expect("realization file");
            for l in lines {
                writeln!(f, "{l}").expect("write realization");
            }
            write_ms = Some(write_ms.unwrap_or(0.0) + wt.elapsed().as_secs_f64() * 1000.0);
        }
    }
    if let Some(path) = &cons_out {
        let wt = Instant::now();
        let mut f = std::fs::File::create(path).expect("consistency file");
        writeln!(f, "{}", consistency_verdict(&out, rules)).expect("write consistency");
        write_ms = Some(write_ms.unwrap_or(0.0) + wt.elapsed().as_secs_f64() * 1000.0);
    }
    let measured = measures(
        &out,
        &input,
        axioms.len(),
        read_ms,
        &times,
        &add_times,
        rss_read,
        heap.then(|| PEAK.load(Ordering::Relaxed)),
    );
    let mut out_json = report(answer(&out, &excluded, rules), measured);
    if let Some(obj) = out_json.as_object_mut() {
        if let Some(w_ms) = write_ms {
            obj.insert("writeMs".into(), serde_json::json!(w_ms));
        }
        if task != Task::Classification || real_out.is_some() {
            let median = |xs: &[f64]| {
                let mut v = xs.to_vec();
                v.sort_by(|a, b| a.total_cmp(b));
                v.get(v.len() / 2).copied().unwrap_or(0.0)
            };
            obj.insert("task".into(), serde_json::json!(task.as_str()));
            if let Some((ind_count, assertions)) = real_meta {
                obj.insert("realizeMs".into(), serde_json::json!(realize_times));
                obj.insert(
                    "realizeMedianMs".into(),
                    serde_json::json!(median(&realize_times)),
                );
                obj.insert(
                    "totalReasonMs".into(),
                    serde_json::json!(total_reason_times),
                );
                obj.insert(
                    "totalReasonMedianMs".into(),
                    serde_json::json!(median(&total_reason_times)),
                );
                obj.insert("individuals".into(), serde_json::json!(ind_count));
                obj.insert("classAssertions".into(), serde_json::json!(assertions));
            }
        }
    }
    println!("{out_json}");
}

/// The report's line: the fields of [`answer`] and those of [`measures`].
fn report(answer: serde_json::Value, measures: serde_json::Value) -> serde_json::Value {
    let mut report = answer;
    if let (Some(r), serde_json::Value::Object(m)) = (report.as_object_mut(), measures) {
        r.extend(m);
    }
    report
}

/// The fields of the report that count and time the run.
#[allow(clippy::too_many_arguments)]
fn measures(
    out: &sparkles_owl::classify::Classification,
    input: &str,
    axioms: usize,
    read_ms: f64,
    times: &[f64],
    add_times: &[f64],
    rss_read: Option<u64>,
    peak_heap: Option<isize>,
) -> serde_json::Value {
    let s = &out.stats;
    let median = |times: &[f64]| {
        let mut v = times.to_vec();
        v.sort_by(|a, b| a.total_cmp(b));
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    serde_json::json!({
        "input": input,
        "axioms": axioms,
        "classes": out.taxonomy.classes().count(),
        "nodes": out.taxonomy.nodes().len(),
        "unsatisfiable": out.taxonomy.unsatisfiable().count(),
        "consistent": out.consistent,
        "conjunctions": s.conjunctions,
        "clauses": s.clauses,
        "dlContexts": s.dl_contexts,
        "dlTests": s.dl_tests,
        "dlStored": s.dl_stored,
        "dlWork": s.dl_work,
        "aboxIndividuals": s.abox_individuals,
        "aboxCandidates": s.abox_candidates,
        "aboxGroups": s.abox_groups,
        "aboxWork": s.abox_work,
        "aboxDiscardedDlWork": s.abox_discarded_dl_work,
        "hybridEvidence": {
            "abandoned":s.hybrid_evidence.abandoned, "modelChecks":s.hybrid_evidence.model_checks,
            "literals":s.hybrid_evidence.literals, "propagations":s.hybrid_evidence.propagations,
            "assembly":s.hybrid_evidence.assembly,"models":s.hybrid_evidence.models,"isolatedRows":s.hybrid_evidence.isolated_rows,"pending":s.hybrid_evidence.pending,
            "refutations":s.hybrid_evidence.refutations,"variables":s.hybrid_evidence.variables,"clauses":s.hybrid_evidence.clauses,
            "decisions":s.hybrid_evidence.decisions,"conflicts":s.hybrid_evidence.conflicts,"resolutions":s.hybrid_evidence.resolutions},
        "hybridWork": s.hybrid_work,
        "hybridCertified":s.hybrid_certified,
        "shapeRuns": s.shape_runs,
        "shapeCertified": s.shape_certified,
        "localityRows": s.locality_rows,
        "boundsRuns": s.bounds_runs,
        "boundsSettled": s.bounds_settled,
        "boundsGuarded": s.bounds_guarded,
        "boundsSplit": s.bounds_split,
        "boundsTableau": s.bounds_tableau,
        "boundsCertified": s.bounds_certified,
        "localityWork": s.locality_work,
        "localityDiscardedDlWork": s.locality_discarded_dl_work,
        "dlRootedSpent": s.dl_rooted_spent,
        "dlRootedRestarts": s.dl_rooted_restarts,
        "dlRootedMerged": s.dl_rooted_merged,
        "dlRootedSplits": s.dl_rooted_splits,
        "dlRootedLeaves": s.dl_rooted_leaves,
        "dlTestsHeld": s.dl_tests_held,
        "dlTestingMs": s.dl_testing.as_secs_f64() * 1000.0,
        "threads": s.threads,
        "readMs": read_ms,
        "classifyMs": times,
        "classifyMedianMs": median(times),
        "addMs": median(add_times),
        "indexMs": s.index.as_secs_f64() * 1000.0,
        "saturationMs": s.saturation.as_secs_f64() * 1000.0,
        "taxonomyMs": s.taxonomy.as_secs_f64() * 1000.0,
        "coverageMs": s.coverage.as_secs_f64() * 1000.0,
        "coverageOver": s.coverage_over,
        "coverageStopped": s.coverage_stopped,
        "contexts": s.contexts,
        "conclusions": s.conclusions,
        "estimatedBytes": s.memory,
        "peakEstimatedBytes": s.peak_memory,
        "peakRssKibAfterRead": rss_read,
        "peakRssKib": peak_rss_kib(),
        "peakHeapBytes": peak_heap,
    })
}

/// The fields of the report that say what the answer claims: whether it is complete, the
/// axioms it left out and the fallbacks it took. An answer claims every subsumption only
/// when `complete` is true, `incomplete` is empty, `outside` is 0 and no fallback is set.
fn answer(
    out: &sparkles_owl::classify::Classification,
    excluded: &[sparkles_owl::classify::Excluded],
    rules: usize,
) -> serde_json::Value {
    let s = &out.stats;
    let outside = excluded
        .iter()
        .filter(|e| matches!(e.gap, Gap::Outside { .. }))
        .count();
    let mut partial: std::collections::BTreeMap<&str, usize> = Default::default();
    for e in excluded {
        if let Gap::Partial(why) = e.gap {
            *partial.entry(why).or_default() += 1;
        }
    }
    // the SWRL rules the reader passed over are outside what the coverage can test, so
    // they leave the consistency unknown and every class incomplete, unless the axioms
    // are inconsistent without them
    let open = open_rules(out, rules);
    let incomplete: Vec<&str> = if open > 0 {
        out.taxonomy
            .classes()
            .map(|c| c.as_str())
            .filter(|c| {
                *c != sparkles_owl::vocab::OWL_THING && *c != sparkles_owl::vocab::OWL_NOTHING
            })
            .collect()
    } else {
        out.incomplete.iter().map(|c| c.as_str()).collect()
    };
    serde_json::json!({
        "complete": out.complete && open == 0,
        "completeForTaken": out.complete_for_taken,
        "incomplete": incomplete,
        "consistency": consistency_verdict(out, rules),
        "outside": outside + open,
        "rules": rules,
        "tier": s.tier.as_str(),
        "outsideHorn": s.outside_el.horn,
        "outsideDisjunctive": s.outside_el.disjunctive,
        "outsideGlobal": s.outside_el.global,
        "outsideTaken": s.outside_el.taken,
        "hornOverBudget": s.horn_over_budget,
        "hornDeferred": s.horn_deferred,
        "hornRangesLeftOut": s.horn_ranges_left_out,
        "dlOverBudget": s.dl_over_budget,
        "dlCountingOver": s.dl_counting_over,
        "dlRootedOver": s.dl_rooted_over,
        "dlRootedDeclined": s.dl_rooted_declined,
        "dlAttemptOver": s.dl_attempt_over,
        "partial": partial,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example's counting allocator measures exactly the same interval as
    /// `--heap`. Run this single test in a child so parallel harness allocations
    /// cannot contribute to its process-wide peak.
    #[test]
    fn dl_core_role_chain_respects_physical_heap_limit() {
        const CHILD: &str = "SPARKLES_TEST_HYBRID_HEAP_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::dl_core_role_chain_respects_physical_heap_limit",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        use std::fmt::Write;
        let mut src = String::from(
            "Prefix(:=<urn:palette:>) Ontology(ObjectPropertyRange(:p ObjectOneOf(:red :blue)) FunctionalObjectProperty(:p)",
        );
        for i in 0..800 {
            write!(src, " SubObjectPropertyOf(:r{i} :r{})", i + 1).unwrap();
        }
        src.push(')');
        let doc = ofn_read::parse(&src).unwrap();
        let cap = 3_000_000;
        let limits = Limits {
            threads: 1,
            max_memory: Some(cap),
            dl_work: Some(524_288),
            ..Limits::default()
        };
        PEAK.store(0, Ordering::Relaxed);
        HELD.store(0, Ordering::Relaxed);
        COUNT.store(true, Ordering::Relaxed);
        let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let answer = sat.classify(&rows, None, &limits);
        COUNT.store(false, Ordering::Relaxed);
        let peak = PEAK.load(Ordering::Relaxed);
        assert!(peak <= cap as isize, "physical peak {peak}, cap {cap}");
        match answer {
            Ok(out) => assert!(out.stats.peak_memory <= cap),
            Err(sparkles_owl::classify::Error::Memory { .. }) => (),
            Err(e) => panic!("{e}"),
        }
        eprintln!("800-inclusion classification heap peak: {peak} bytes");
    }

    /// Keep the diagnostic report schema explicit.
    #[test]
    fn the_report_has_every_field() {
        let doc = ofn_read::parse_with(
            "Prefix(:=<http://example.org/h#>) Ontology(SubClassOf(:A :B))",
            ofn_read::Options { skip_rules: true },
        )
        .expect("parse");
        let mut k = Classifier::of(&doc.axioms);
        let out = k.classify(&Limits::default()).expect("classify");
        let r = report(
            answer(&out, &k.excluded(), 0),
            measures(&out, "in", 1, 0.0, &[1.0], &[1.0], None, None),
        );
        let mut have: Vec<&str> = r.as_object().unwrap().keys().map(|k| k.as_str()).collect();
        have.sort_unstable();
        let mut want = vec![
            "aboxIndividuals",
            "aboxCandidates",
            "aboxGroups",
            "aboxWork",
            "aboxDiscardedDlWork",
            "addMs",
            "axioms",
            "boundsCertified",
            "boundsGuarded",
            "boundsRuns",
            "boundsSettled",
            "boundsSplit",
            "boundsTableau",
            "classes",
            "classifyMedianMs",
            "classifyMs",
            "clauses",
            "complete",
            "completeForTaken",
            "conclusions",
            "conjunctions",
            "consistency",
            "consistent",
            "contexts",
            "coverageMs",
            "coverageOver",
            "coverageStopped",
            "dlAttemptOver",
            "dlContexts",
            "dlCountingOver",
            "dlOverBudget",
            "dlRootedDeclined",
            "dlRootedLeaves",
            "dlRootedMerged",
            "dlRootedOver",
            "dlRootedRestarts",
            "dlRootedSpent",
            "dlRootedSplits",
            "dlStored",
            "dlTests",
            "dlTestingMs",
            "dlTestsHeld",
            "dlWork",
            "estimatedBytes",
            "hornDeferred",
            "hornOverBudget",
            "hornRangesLeftOut",
            "hybridCertified",
            "hybridEvidence",
            "hybridWork",
            "incomplete",
            "indexMs",
            "input",
            "localityDiscardedDlWork",
            "localityRows",
            "localityWork",
            "nodes",
            "outside",
            "outsideDisjunctive",
            "outsideGlobal",
            "outsideHorn",
            "outsideTaken",
            "partial",
            "peakEstimatedBytes",
            "peakHeapBytes",
            "peakRssKib",
            "peakRssKibAfterRead",
            "readMs",
            "rules",
            "saturationMs",
            "shapeCertified",
            "shapeRuns",
            "taxonomyMs",
            "threads",
            "tier",
            "unsatisfiable",
        ];
        want.sort_unstable();
        assert_eq!(have, want);
    }

    #[test]
    fn realization_lines_include_declared_individuals_and_inconsistency() {
        let doc = ofn_read::parse_with(
            "Prefix(:=<http://example.org/h#>)
             Ontology(
               Declaration(Class(:A))
               Declaration(Class(:B))
               Declaration(NamedIndividual(:i1))
               Declaration(NamedIndividual(:orphan))
               SubClassOf(:A :B)
               ClassAssertion(:A :i1)
             )",
            ofn_read::Options { skip_rules: true },
        )
        .expect("parse");
        let mut k = Classifier::of(&doc.axioms);
        let out = k.classify(&Limits::default()).expect("classify");
        let real = k.realization().expect("realization");
        let sig_inds = signature_individuals(&doc.axioms);
        let (lines, ind_count, assertions) = realization_lines(&real, &out, &sig_inds);
        assert_eq!(ind_count, 2);
        assert_eq!(assertions, 4);
        assert!(lines.contains(&"IND http://example.org/h#i1".to_owned()));
        assert!(lines.contains(&"IND http://example.org/h#orphan".to_owned()));
        assert!(lines.contains(&"TYPE http://example.org/h#i1 http://example.org/h#A".to_owned()));
        assert!(lines.contains(&"TYPE http://example.org/h#i1 http://example.org/h#B".to_owned()));
        assert!(lines.contains(&format!(
            "TYPE http://example.org/h#orphan {}",
            sparkles_owl::vocab::OWL_THING
        )));

        let inc = ofn_read::parse_with(
            "Prefix(:=<http://example.org/h#>)
             Ontology(
               Declaration(Class(:A))
               Declaration(NamedIndividual(:i1))
               SubClassOf(:A owl:Nothing)
               ClassAssertion(:A :i1)
             )",
            ofn_read::Options { skip_rules: true },
        )
        .expect("parse");
        let mut ki = Classifier::of(&inc.axioms);
        let out_i = ki.classify(&Limits::default()).expect("classify");
        let real_i = ki.realization().expect("realization");
        let sig_i = signature_individuals(&inc.axioms);
        let (lines_i, ind_count_i, assertions_i) = realization_lines(&real_i, &out_i, &sig_i);
        assert_eq!(ind_count_i, 1);
        assert_eq!(assertions_i, 0);
        assert_eq!(
            lines_i,
            vec![
                "INCONSISTENT".to_owned(),
                "IND http://example.org/h#i1".to_owned(),
            ]
        );
        assert_eq!(consistency_verdict(&out, 0), "consistent");
        assert_eq!(consistency_verdict(&out, 1), "unknown");
        assert_eq!(consistency_verdict(&out_i, 0), "inconsistent");
        // a rule cannot make inconsistent axioms consistent, so it leaves that answer whole
        assert_eq!(consistency_verdict(&out_i, 1), "inconsistent");
        let with_rule = answer(&out_i, &[], 1);
        assert_eq!(with_rule["complete"], serde_json::json!(true));
        assert_eq!(with_rule["outside"], serde_json::json!(0));
        assert_eq!(with_rule["rules"], serde_json::json!(1));
        let open = answer(&out, &[], 1);
        assert_eq!(open["complete"], serde_json::json!(false));
        assert_eq!(open["outside"], serde_json::json!(1));
    }
}
