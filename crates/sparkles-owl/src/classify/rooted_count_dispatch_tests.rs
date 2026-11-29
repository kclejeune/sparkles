//! Item 1535's oracle for the rooted counting dispatch. Each case runs on one thread
//! twice, once with every counting lookup answered by the original scan and once as
//! the classifier runs, and the two runs must agree on the taxonomy, the excluded
//! classes, the completeness flags and every work count. Inputs whose rooted tables
//! are shorter than [`ROOTED_DISPATCH_ROWS`] must make no indexed lookup. Inputs at
//! the threshold must make indexed lookups, and a one-thread sweep of work bounds
//! stops them inside the rooted loops, including on the reads of skipped rows.

use super::dl_root::count::dispatch_probe;
use super::dl_rules::{ROOTED_DISPATCH_ROWS, scan_only};
use super::*;

/// Appends `decoys` unrelated qualified at-most restrictions, so that the rooted
/// tables are long and a premise meets few of their rows. Their roles form chains of
/// four subroles, so that a premise over one of them reaches several buckets, and a
/// decoy individual holds some of their holders and has edges over their roles, so
/// that the holder lookup and the role lookups also find rows that apply.
fn with_decoys(text: &str, decoys: usize) -> String {
    let end = text.rfind(')').expect("an ontology");
    let mut out = text[..end].to_string();
    for i in 0..decoys {
        out.push_str(&format!(
            "SubClassOf(<urn:decoy:G{i}> ObjectMaxCardinality(1 <urn:decoy:r{i}> \
             <urn:decoy:F{i}>))\n"
        ));
        if i % 4 != 0 {
            out.push_str(&format!(
                "SubObjectPropertyOf(<urn:decoy:r{i}> <urn:decoy:r{}>)\n",
                i - 1
            ));
        }
        if i % 8 == 3 {
            out.push_str(&format!(
                "ClassAssertion(<urn:decoy:G{i}> <urn:decoy:a>)\n\
                 ObjectPropertyAssertion(<urn:decoy:r{i}> <urn:decoy:a> <urn:decoy:b{i}>)\n\
                 ClassAssertion(<urn:decoy:F{i}> <urn:decoy:b{i}>)\n"
            ));
        }
    }
    out.push_str(")\n");
    out
}

fn fixture(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// Everything a run reports that the dispatch must not change.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    complete: bool,
    complete_for_taken: bool,
    dl_work: usize,
    dl_rooted_spent: usize,
    dl_stored: usize,
    conclusions: usize,
    dl_rooted_over: bool,
    dl_over_budget: bool,
    dl_counting_over: bool,
    taxonomy: String,
    excluded: String,
}

fn run(
    ax: &[crate::model::Axiom],
    scan: bool,
    expansion: Expansion,
    work: Option<usize>,
) -> Outcome {
    scan_only::set(scan);
    let mut k = Classifier::of(ax);
    let out = k.classify(&Limits {
        threads: 1,
        counting: true,
        rooted: true,
        dl_work: work,
        expansion,
        ..Limits::default()
    });
    scan_only::set(false);
    let out = out.expect("a classification");
    let s = &out.stats;
    Outcome {
        complete: out.complete,
        complete_for_taken: out.complete_for_taken,
        dl_work: s.dl_work,
        dl_rooted_spent: s.dl_rooted_spent,
        dl_stored: s.dl_stored,
        conclusions: s.conclusions,
        dl_rooted_over: s.dl_rooted_over,
        dl_over_budget: s.dl_over_budget,
        dl_counting_over: s.dl_counting_over,
        taxonomy: format!("{:?}", out.taxonomy.axioms()),
        excluded: format!("{:?}", k.excluded()),
    }
}

/// Bounds that stop a run of `total` work at many points: a Fibonacci sweep and
/// fractions of the total.
fn bounds(total: usize) -> Vec<usize> {
    let mut bounds = vec![total.saturating_sub(1), total / 2, total / 3];
    let (mut a, mut b) = (1, 2);
    while a < total {
        bounds.push(a);
        (a, b) = (b, a + b);
    }
    bounds.sort_unstable();
    bounds.dedup();
    bounds.retain(|&w| w > 0);
    bounds
}

#[test]
fn rooted_counting_dispatch_matches_the_scan_on_completed_and_bounded_runs() {
    // Generated at-most and qualified inputs of items 1229 and 1232 (`genat.py` and
    // `genatq.py` of the rooted at-most agreement run), each with one maximum row.
    let cases = [
        "dl_rooted_count/a1000000.ofn",
        "dl_rooted_count/q2000000.ofn",
        "dl_rooted_count/q2000001.ofn",
    ];
    let below = 48;
    assert!(below + 1 < ROOTED_DISPATCH_ROWS);
    let (mut indexed, mut skipped, mut bounded, mut stops) = (0, 0, 0, 0);
    for name in cases {
        for decoys in [0, below, ROOTED_DISPATCH_ROWS] {
            let text = with_decoys(&fixture(name), decoys);
            let ax = crate::ofn_read::parse(&text)
                .unwrap_or_else(|e| panic!("parsing {name}: {e:?}"))
                .axioms;
            let long = decoys >= ROOTED_DISPATCH_ROWS;
            for expansion in [Expansion::Cautious, Expansion::Eager] {
                let case = format!("{name} decoys {decoys} {expansion:?}");
                let base = run(&ax, true, expansion, None);
                assert_eq!(
                    dispatch_probe::take()[0],
                    0,
                    "{case}: the scan arm used a table"
                );
                let tip = run(&ax, false, expansion, None);
                let [lookups, rows, _] = dispatch_probe::take();
                assert_eq!(base, tip, "{case}");
                if !long {
                    assert_eq!(
                        (lookups, rows),
                        (0, 0),
                        "{case}: a short table used an index"
                    );
                    continue;
                }
                assert!(lookups > 0, "{case}: no rooted lookup used a table");
                indexed += lookups;
                skipped += rows;
                for work in bounds(base.dl_work + base.dl_rooted_spent) {
                    let base = run(&ax, true, expansion, Some(work));
                    dispatch_probe::take();
                    let tip = run(&ax, false, expansion, Some(work));
                    stops += dispatch_probe::take()[2];
                    bounded += usize::from(!base.complete_for_taken || base.dl_rooted_over);
                    assert_eq!(base, tip, "{case} work {work}");
                }
            }
        }
    }
    // The comparison is not vacuous. The dispatch skipped rows, some bounded runs
    // stopped short, and some stopped on the read of a skipped row rather than of a
    // candidate.
    assert!(indexed > 0 && skipped > 0, "no rooted row was skipped");
    assert!(bounded > 0, "no bounded run stopped");
    assert!(stops > 0, "no bounded run stopped inside skipped rows");
}

/// Item 1450's self-count rows meet a ground atom premise through the row's own
/// diagonal of the counted role, not through the row's holder, so a premise whose atom
/// is a self-count atom reads the whole maximum table. Long tables must give the
/// answers and work counts of the scan, whichever of the holder and the diagonal
/// arrives last.
#[test]
fn rooted_counting_dispatch_keeps_the_self_count_rows_of_a_ground_diagonal() {
    let cases = [
        "ClassAssertion(:H :a)
         ClassAssertion(ObjectHasSelf(:s) :a)
         SubClassOf(:H ObjectMaxCardinality(1 :s))
         ClassAssertion(ObjectSomeValuesFrom(:s :B) :a)
         ObjectPropertyAssertion(:t :c :a)
         SubClassOf(ObjectSomeValuesFrom(:t :B) :W)",
        "ClassAssertion(ObjectHasSelf(:s) :a)
         ClassAssertion(:G :a)
         SubClassOf(:G :H)
         SubClassOf(:H ObjectMaxCardinality(1 :s :B))
         ClassAssertion(:B :a)
         ClassAssertion(ObjectSomeValuesFrom(:s ObjectIntersectionOf(:B :K)) :a)
         ObjectPropertyAssertion(:t :c :a)
         SubClassOf(ObjectSomeValuesFrom(:t :K) :W)",
    ];
    let mut indexed = 0;
    for (n, body) in cases.into_iter().enumerate() {
        let text = format!(
            "Prefix(:=<http://ex.org/>)\nOntology(\n\
             SubClassOf(:Query ObjectUnionOf(:Left :Right))\n\
             SubClassOf(:Left :Answer)\nSubClassOf(:Right :Answer)\n\
             SubClassOf(:Probe ObjectOneOf(:a))\nSubClassOf(:Other ObjectOneOf(:c))\n\
             {body}\n)"
        );
        let text = with_decoys(&text, ROOTED_DISPATCH_ROWS);
        let ax = crate::ofn_read::parse(&text)
            .unwrap_or_else(|e| panic!("parsing case {n}: {e:?}"))
            .axioms;
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let base = run(&ax, true, expansion, None);
            dispatch_probe::take();
            let tip = run(&ax, false, expansion, None);
            indexed += dispatch_probe::take()[0];
            assert_eq!(base, tip, "case {n} {expansion:?}");
            assert!(base.complete, "case {n} {expansion:?}: {}", base.excluded);
            // c's query reads its t-successor's filler from the maximum at the constant
            // a, which counts a as its own neighbour
            let out = Classifier::of(&ax)
                .classify(&Limits {
                    threads: 1,
                    counting: true,
                    rooted: true,
                    expansion,
                    ..Limits::default()
                })
                .expect("a classification");
            let class = |name: &str| crate::model::Class::new(format!("http://ex.org/{name}"));
            assert!(
                out.taxonomy.is_subclass(&class("Other"), &class("W")),
                "case {n} {expansion:?}"
            );
        }
    }
    assert!(indexed > 0, "no rooted lookup used a table");
}
