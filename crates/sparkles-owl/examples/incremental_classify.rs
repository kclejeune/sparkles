//! Measures runs of a kept classifier after single-axiom edits against a classifier
//! that starts again, for roadmap item 753.
//!
//! ```text
//! incremental_classify [--threads N] [--edits N] [--seed N] [--check] [--abox] [--el-only] [--eager] [--batch N] [--no-coverage] [--kept-only] [--dump-edits DIR] INPUT
//! ```
//!
//! INPUT is functional-style syntax. The classifier runs once over the file, the cold
//! run. Each edit then removes one class axiom, chosen by the seed among the
//! `SubClassOf`, `EquivalentClasses` and `DisjointClasses` axioms, classifies, adds the
//! axiom back and classifies again. A classifier that starts again over the same
//! axioms gives the time of a full run after each removal, and with `--check` its
//! taxonomy and its incomplete classes must equal the kept classifier's after every
//! run. With `--batch N` each edit removes N such axioms at once and returns them
//! together, `--no-coverage` leaves the coverage pass out, and `--kept-only` leaves the
//! fresh classifiers out, so it does not combine with `--check`. `--dump-edits DIR`
//! writes the axioms of each edit to `DIR/edit-N.ofn`, for another reasoner to make the same edits.
//! The output is one JSON
//! line: the cold run, the medians and the extremes of the kept and the full runs, how
//! many kept runs kept contexts, the contexts they cleared, the median time of the
//! index with the normalization, of the saturation and of the taxonomy in the kept and
//! in the full runs, and the classifier's estimate of the bytes it keeps and of its
//! peak, with the steps of the kept runs that started again and of the cold run. The
//! steps also give `Stats::marking`, the part of the saturation from the end of the
//! first saturation and of Tier D's tests to the end of the stage: the marking of real
//! contexts with the facts, the key merges, the witnesses and the worlds, and the counts
//! and diagnostics that close the stage, and `Stats::coverage`, the pass that decides
//! which classes keep their complete answer when the run leaves axioms out. The line
//! also gives the time of the first kept run on its own, and for each edit the shape of the
//! removed axiom with the coverage pass of its removal and of its return. With `--abox`
//! the edited axiom is chosen among the assertions about individuals instead. On Linux
//! the line also gives the resident bytes of the process before the first edit's run
//! and their peak during it, which no full run beside it has touched, and the peak
//! after the cold run, which takes in the parse.

use sparkles_owl::classify::{Classifier, Limits};
use sparkles_owl::model::AxiomKind;
use sparkles_owl::{Axiom, ofn_read};
use std::time::{Duration, Instant};

#[global_allocator]
static GLOBAL: sparkles_alloc::Mimalloc = sparkles_alloc::Mimalloc;

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// The resident bytes of the process and their peak since the last [`reset_peak`], from
/// `/proc/self/status`, or zeros where it cannot be read.
fn resident() -> (u64, u64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
            .map_or(0, |kb| kb * 1024)
    };
    (field("VmRSS:"), field("VmHWM:"))
}

/// The variant of a class expression, such as `ObjectSomeValuesFrom`.
fn variant(e: &impl std::fmt::Debug) -> String {
    let d = format!("{e:?}");
    d.split(['(', ' ', '{']).next().unwrap_or("").to_string()
}

/// The shape of an edited axiom: its kind and the variants of its class expressions.
fn shape(a: &AxiomKind) -> String {
    match a {
        AxiomKind::SubClassOf(l, r) => format!("SubClassOf({},{})", variant(l), variant(r)),
        AxiomKind::EquivalentClasses(xs) => format!(
            "EquivalentClasses({})",
            xs.iter().map(variant).collect::<Vec<_>>().join(",")
        ),
        other => variant(other),
    }
}

/// Sets the peak of the resident bytes to what the process holds now.
fn reset_peak() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

/// The median, the least and the greatest of the times, in milliseconds.
fn spread(mut v: Vec<f64>) -> (f64, f64, f64) {
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    v.sort_by(|a, b| a.total_cmp(b));
    (v[v.len() / 2], v[0], v[v.len() - 1])
}

fn main() {
    let mut threads = 4usize;
    let mut edits = 20usize;
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut el_only = false;
    let mut eager = false;
    let mut check = false;
    let mut abox = false;
    let mut batch = 1usize;
    let mut coverage = true;
    let mut kept_only = false;
    let mut dump: Option<std::path::PathBuf> = None;
    let mut input = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--dump-edits" {
            dump = Some(args.next().expect("--dump-edits DIR").into());
            continue;
        }
        let mut number = || args.next().and_then(|s| s.parse::<u64>().ok());
        match a.as_str() {
            "--threads" => threads = number().expect("--threads N") as usize,
            "--edits" => edits = number().expect("--edits N") as usize,
            "--seed" => seed = number().expect("--seed N") | 1,
            "--batch" => batch = (number().expect("--batch N") as usize).max(1),
            "--kept-only" => kept_only = true,
            "--no-coverage" => coverage = false,
            "--el-only" => el_only = true,
            "--eager" => eager = true,
            "--check" => check = true,
            "--abox" => abox = true,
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
    let input = input.expect(
        "usage: incremental_classify [--threads N] [--edits N] [--seed N] [--check] [--abox] [--el-only] [--eager] [--batch N] [--no-coverage] [--kept-only] [--dump-edits DIR] [--] INPUT",
    );
    assert!(
        !(check && kept_only),
        "--check compares with the fresh runs that --kept-only leaves out"
    );
    let text = std::fs::read_to_string(&input).expect("the input file");
    let doc = ofn_read::parse(&text).expect("functional-style syntax");
    let held: Vec<Axiom> = doc.axioms;
    let limits = Limits {
        threads,
        el_only,
        coverage,
        expansion: if eager {
            sparkles_owl::classify::Expansion::Eager
        } else {
            sparkles_owl::classify::Expansion::Cautious
        },
        ..Limits::default()
    };
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut kept = Classifier::of(&held);
    let t = Instant::now();
    let cold = kept.classify(&limits).expect("the cold run");
    let cold_ms = ms(t.elapsed());
    let cold_hwm = resident().1;
    let mut first_rss: Option<(u64, u64)> = None;
    let candidates: Vec<usize> = held
        .iter()
        .enumerate()
        .filter(|(_, a)| {
            if abox {
                matches!(
                    a.kind,
                    AxiomKind::ClassAssertion(..)
                        | AxiomKind::ObjectPropertyAssertion(..)
                        | AxiomKind::DataPropertyAssertion(..)
                        | AxiomKind::SameIndividual(_)
                )
            } else {
                matches!(
                    a.kind,
                    AxiomKind::SubClassOf(..)
                        | AxiomKind::EquivalentClasses(_)
                        | AxiomKind::DisjointClasses(_)
                )
            }
        })
        .map(|(i, _)| i)
        .collect();
    let (mut removals, mut returns, mut full) = (Vec::new(), Vec::new(), Vec::new());
    let (mut incremental, mut cleared, mut runs) = (0usize, Vec::new(), 0usize);
    let (mut memory, mut peak) = (cold.stats.memory, cold.stats.peak_memory);
    // the steps of the kept runs and of the full runs: the index with the
    // normalization, the saturation, the taxonomy, the part of the saturation after
    // its first pass and the coverage pass of a run that leaves axioms out
    let (mut kept_steps, mut full_steps, mut restart_steps) = (
        [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
        [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
        [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
    );
    let steps = |into: &mut [Vec<f64>; 5], s: &sparkles_owl::classify::Stats| {
        into[0].push(ms(s.index));
        into[1].push(ms(s.saturation));
        into[2].push(ms(s.taxonomy));
        into[3].push(ms(s.marking));
        into[4].push(ms(s.coverage));
    };
    // the time of the first kept run, which no earlier edit prepared
    let mut first_edit_ms: Option<f64> = None;
    // the shape of each removed axiom with the coverage pass of its removal and return
    let mut edit_shapes: Vec<String> = Vec::new();
    let contexts = cold.stats.contexts;
    for edit in 0..edits {
        if candidates.is_empty() {
            break;
        }
        let mut at = std::collections::BTreeSet::new();
        while at.len() < batch.min(candidates.len()) {
            at.insert(candidates[next() as usize % candidates.len()]);
        }
        let edited: Vec<Axiom> = at.iter().map(|&i| held[i].clone()).collect();
        let axiom = &edited[0];
        if let Some(dir) = &dump {
            let text = sparkles_owl::ofn::document(
                &sparkles_owl::ofn::Renderer::default(),
                &sparkles_owl::model::Header::default(),
                &edited,
            );
            std::fs::write(dir.join(format!("edit-{edit}.ofn")), text).expect("the edit's file");
        }
        // the removal
        kept.remove(&edited);
        reset_peak();
        let before = resident().0;
        let t = Instant::now();
        let out = kept.classify(&limits).expect("the run after a removal");
        removals.push(ms(t.elapsed()));
        first_edit_ms.get_or_insert(ms(t.elapsed()));
        let removal_coverage = ms(out.stats.coverage);
        first_rss.get_or_insert((before, resident().1));
        runs += 1;
        incremental += usize::from(out.stats.incremental);
        if out.stats.incremental {
            cleared.push(out.stats.cleared as f64);
            steps(&mut kept_steps, &out.stats);
        } else {
            steps(&mut restart_steps, &out.stats);
        }
        memory = memory.max(out.stats.memory);
        peak = peak.max(out.stats.peak_memory);
        if !kept_only {
            let rest: Vec<Axiom> = held
                .iter()
                .enumerate()
                .filter(|(i, _)| !at.contains(i))
                .map(|(_, a)| a.clone())
                .collect();
            let mut fresh = Classifier::of(&rest);
            let t = Instant::now();
            let want = fresh.classify(&limits).expect("the full run");
            full.push(ms(t.elapsed()));
            steps(&mut full_steps, &want.stats);
            if check {
                assert!(
                    out.taxonomy == want.taxonomy,
                    "the taxonomies differ after a removal"
                );
                assert!(
                    out.complete == want.complete && out.incomplete == want.incomplete,
                    "the incomplete classes differ after a removal"
                );
                assert!(kept.excluded() == fresh.excluded());
            }
            drop(fresh);
        }
        // the return
        kept.add(&edited);
        let t = Instant::now();
        let out = kept.classify(&limits).expect("the run after a return");
        returns.push(ms(t.elapsed()));
        edit_shapes.push(format!(
            "[\"{}\",{removal_coverage:.3},{:.3}]",
            shape(&axiom.kind),
            ms(out.stats.coverage)
        ));
        runs += 1;
        incremental += usize::from(out.stats.incremental);
        if out.stats.incremental {
            cleared.push(out.stats.cleared as f64);
            steps(&mut kept_steps, &out.stats);
        } else {
            steps(&mut restart_steps, &out.stats);
        }
        memory = memory.max(out.stats.memory);
        peak = peak.max(out.stats.peak_memory);
        if check {
            assert!(
                out.taxonomy == cold.taxonomy,
                "the taxonomies differ after a return"
            );
            assert!(
                out.complete == cold.complete && out.incomplete == cold.incomplete,
                "the incomplete classes differ after a return"
            );
        }
    }
    let (rm, rlo, rhi) = spread(removals);
    let (am, alo, ahi) = spread(returns);
    let (fm, flo, fhi) = spread(full);
    let (cm, clo, chi) = spread(cleared);
    let [ki, ks, kt, km, kc] = kept_steps.map(|v| spread(v).0);
    let [fi, fs, ft, fmk, fc] = full_steps.map(|v| spread(v).0);
    let [xi, xs, xt, xm, xc] = restart_steps.map(|v| spread(v).0);
    let c = &cold.stats;
    let (ci, cs, ct, cmk, cc) = (
        ms(c.index),
        ms(c.saturation),
        ms(c.taxonomy),
        ms(c.marking),
        ms(c.coverage),
    );
    let first = first_edit_ms.unwrap_or(0.0);
    let shapes = edit_shapes.join(",");
    println!(
        "{{\"file\":\"{}\",\"threads\":{threads},\"batch\":{batch},\"coverage\":{coverage},\"eager\":{eager},\"tier\":\"{:?}\",\
         \"axioms\":{},\"classes\":{},\"contexts\":{contexts},\"cold_ms\":{cold_ms:.2},\
         \"runs\":{runs},\"incremental\":{incremental},\
         \"removal_ms\":[{rm:.3},{rlo:.3},{rhi:.3}],\"return_ms\":[{am:.3},{alo:.3},{ahi:.3}],\
         \"full_ms\":[{fm:.2},{flo:.2},{fhi:.2}],\"cleared\":[{cm},{clo},{chi}],\
         \"first_edit_ms\":{first:.3},\"edit_coverage_ms\":[{shapes}],\
         \"kept_steps_ms\":[{ki:.3},{ks:.3},{kt:.3},{km:.3},{kc:.3}],\
         \"full_steps_ms\":[{fi:.3},{fs:.3},{ft:.3},{fmk:.3},{fc:.3}],\"abox\":{abox},\
         \"restart_steps_ms\":[{xi:.3},{xs:.3},{xt:.3},{xm:.3},{xc:.3}],\
         \"cold_steps_ms\":[{ci:.3},{cs:.3},{ct:.3},{cmk:.3},{cc:.3}],\
         \"cold_memory\":{},\"cold_peak\":{},\"kept_memory\":{memory},\"kept_peak\":{peak},\
         \"cold_rss_peak\":{cold_hwm},\"first_edit_rss\":[{},{}],\"checked\":{check}}}",
        std::path::Path::new(&input)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(""),
        cold.stats.tier,
        held.len(),
        cold.taxonomy.classes().count(),
        cold.stats.memory,
        cold.stats.peak_memory,
        first_rss.map_or(0, |r| r.0),
        first_rss.map_or(0, |r| r.1),
    );
}
