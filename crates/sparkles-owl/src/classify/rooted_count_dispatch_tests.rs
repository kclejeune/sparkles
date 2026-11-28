//! Item 1535's oracle for the rooted counting dispatch. Each case runs on one thread
//! twice, once with every counting lookup answered by the original scan and once with
//! the dispatch tables, and the two runs must agree on the taxonomy, the excluded
//! classes, the completeness flags and every work count. The bounds sweep stops runs
//! inside the rooted loops, including inside long stretches of rows that the dispatch
//! skips, so the comparison covers where a bounded run stops as well as its answer.

use super::dl_root::count::dispatch_probe;
use super::dl_rules::scan_only;
use super::*;

/// Unrelated qualified at-most restrictions, so that the rooted tables are long and a
/// premise meets few of their rows.
const DECOYS: usize = 48;

/// Appends the decoys. Their roles form chains of four subroles, so that a premise
/// over one of them reaches several buckets, and a decoy individual holds some of
/// their holders and has edges over their roles, so that the holder lookup and the
/// role lookups also find rows that apply.
fn with_decoys(text: &str) -> String {
    let end = text.rfind(')').expect("an ontology");
    let mut out = text[..end].to_string();
    for i in 0..DECOYS {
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

#[test]
fn rooted_counting_dispatch_matches_the_scan_on_completed_and_bounded_runs() {
    // Generated at-most and qualified inputs of items 1229 and 1232
    // (`genat.py` and `genatq.py` of the rooted at-most agreement run), and the two
    // forward fixtures of item 1061 whose rooted runs count.
    let cases = [
        "dl_rooted_count/a1000000.ofn",
        "dl_rooted_count/a1000001.ofn",
        "dl_rooted_count/a1000003.ofn",
        "dl_rooted_count/q2000000.ofn",
        "dl_rooted_count/q2000001.ofn",
        "dl_rooted_count/q2000002.ofn",
        "dl1061/forward/s1-g1-002-count.ofn",
        "dl1061/forward/s2-g2-298-count.ofn",
    ];
    let (mut indexed, mut skipped, mut bounded, mut stops) = (0, 0, 0, 0);
    for name in cases {
        for decoys in [false, true] {
            let text = fixture(name);
            let text = if decoys { with_decoys(&text) } else { text };
            let ax = crate::ofn_read::parse(&text)
                .unwrap_or_else(|e| panic!("parsing {name}: {e:?}"))
                .axioms;
            for expansion in [Expansion::Cautious, Expansion::Eager] {
                let base = run(&ax, true, expansion, None);
                dispatch_probe::take();
                let tip = run(&ax, false, expansion, None);
                let [lookups, rows, _] = dispatch_probe::take();
                indexed += lookups;
                skipped += rows;
                assert_eq!(base, tip, "{name} decoys {decoys} {expansion:?}");
                let total = base.dl_work + base.dl_rooted_spent;
                let mut bounds = vec![total.saturating_sub(1), total / 2, total / 3];
                let (mut a, mut b) = (1, 2);
                while a < total {
                    bounds.push(a);
                    (a, b) = (b, a + b);
                }
                bounds.sort_unstable();
                bounds.dedup();
                for work in bounds.into_iter().filter(|&w| w > 0) {
                    let base = run(&ax, true, expansion, Some(work));
                    dispatch_probe::take();
                    let tip = run(&ax, false, expansion, Some(work));
                    stops += dispatch_probe::take()[2];
                    bounded += usize::from(!base.complete_for_taken || base.dl_rooted_over);
                    assert_eq!(
                        base, tip,
                        "{name} decoys {decoys} {expansion:?} work {work}"
                    );
                }
            }
        }
    }
    // The comparison is not vacuous. The dispatch ran and skipped rows, some bounded
    // runs stopped short, and some stopped while charging skipped rows.
    assert!(indexed > 0, "no rooted lookup used a table");
    assert!(skipped > 0, "no rooted row was skipped");
    assert!(bounded > 0, "no bounded run stopped");
    assert!(stops > 0, "no bounded run stopped inside skipped rows");
}
