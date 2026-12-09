//! Item 1525's differential tests: the anchored search for a clause with an empty head that
//! subsumes a new clause answers as the scan of every such clause that it replaced. The
//! fixtures classify with the index and without it, rooted and not, and must give the same
//! taxonomy, status and work counts, while the oracle checks every answer of the anchored
//! arm against the scan. The admission tests check that the index's growth is admitted
//! before it is made and that a refused insertion leaves the store as it was.

use super::dl_clause::{Clause, Lit, Store, anchor_probe, with_anchor_contradictions};
use super::dl_rules::DlRun;
use super::index::Ex;
use super::saturate::{Concl, Sink};
use super::*;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A sink that admits up to `cap` live bytes, as the run's memory budget does.
struct CapSink<'a> {
    run: &'a DlRun,
    cap: usize,
    live: usize,
}

impl Sink for CapSink<'_> {
    fn send(&mut self, _: Ex, _: Concl) {}
    fn me(&mut self, _: Concl) {}
    fn dl(&self) -> &DlRun {
        self.run
    }
    fn reserve_data(&mut self, bytes: usize) -> bool {
        match self.live.checked_add(bytes) {
            Some(next) if next <= self.cap => {
                self.live = next;
                true
            }
            _ => false,
        }
    }
    fn release_data(&mut self, bytes: usize) {
        self.live = self.live.saturating_sub(bytes);
    }
    fn admit_dl(&mut self, bytes: usize) -> bool {
        self.reserve_data(bytes)
    }
    fn commit_dl(&mut self, bound: usize, retained: usize) {
        assert!(
            retained <= bound,
            "{retained} retained over the bound {bound}"
        );
        self.live = self.live.saturating_sub(bound).saturating_add(retained);
    }
    fn credit_dl(&mut self, bytes: usize) {
        self.live = self.live.saturating_sub(bytes);
    }
    fn worked(&mut self, n: usize) {
        self.run.count(n);
    }
}

#[test]
fn a_refused_anchored_insertion_leaves_the_store_as_it_was() {
    with_anchor_contradictions(true, || {
        let run = DlRun::new(false, Arc::new(AtomicBool::new(false)));
        let mut store = Store::default();
        let mut open = CapSink {
            run: &run,
            cap: usize::MAX,
            live: 0,
        };
        // new keys, rehashes of the bucket map and growth of one bucket
        for k in 0..64u32 {
            assert!(store.add_parts_admitted(vec![Lit::x(1), Lit::y(100 + k)], vec![], &mut open));
            store.check_anchor_layout();
            assert_eq!(open.live, store.bytes());
        }
        assert_eq!(store.anchored(), 64);
        let bytes = store.bytes();
        let anchored = store.anchored();
        let mut refusing = CapSink {
            run: &run,
            cap: 0,
            live: 0,
        };
        assert!(!store.add_parts_admitted(vec![Lit::x(2), Lit::y(7)], vec![], &mut refusing));
        assert!(store.interrupted);
        assert_eq!(store.bytes(), bytes);
        assert_eq!(store.anchored(), anchored);
        store.check_anchor_layout();
        store.interrupted = false;
        assert!(!store.add_admitted(
            Clause::new(vec![Lit::x(3), Lit::y(8)], vec![]),
            &mut refusing
        ));
        assert!(store.interrupted);
        assert_eq!(store.anchored(), anchored);
        assert_eq!(store.bytes(), bytes);
        // a subsumed candidate is answered without admission, through its anchor
        let ((), seen) = anchor_probe::observe(true, || {
            assert!(store.add_parts_admitted(
                vec![Lit::x(1), Lit::x(9), Lit::y(100)],
                vec![],
                &mut refusing
            ));
        });
        assert_eq!(seen.anchored_hits, 1);
        assert_eq!(store.bytes(), bytes);
    });
}

/// The answer and the counts of one classification that the two arms must share.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    consistent: bool,
    complete: bool,
    complete_for_taken: bool,
    /// the IRIs of the classes the answer leaves incomplete, sorted
    incomplete: Vec<String>,
    taxonomy: Vec<String>,
    counts: [usize; 12],
    flags: [bool; 5],
}

fn outcome(out: &Classification) -> Outcome {
    // the taxonomy's own nodes, in a sorted list: each node's classes and, for a node with
    // classes, its parents, which take time linear in the taxonomy
    let t = &out.taxonomy;
    let mut taxonomy = Vec::new();
    for n in t.nodes() {
        let Some(first) = n.classes.first() else {
            continue;
        };
        let names: Vec<&str> = n.classes.iter().map(|c| c.as_str()).collect();
        taxonomy.push(format!("EQ {}", names.join(" ")));
        for &p in &n.parents {
            let parent = t.node(p).classes.first().map_or("", |c| c.as_str());
            taxonomy.push(format!("SUB {} {parent}", first.as_str()));
        }
    }
    taxonomy.sort();
    let st = &out.stats;
    Outcome {
        consistent: out.consistent,
        complete: out.complete,
        complete_for_taken: out.complete_for_taken,
        incomplete: {
            let mut v: Vec<String> = out
                .incomplete
                .iter()
                .map(|c| c.as_str().to_string())
                .collect();
            v.sort();
            v
        },
        taxonomy,
        counts: [
            st.clauses,
            st.dl_contexts,
            st.dl_stored,
            // Anchoring changes the physical reads billed to dl_work.
            // Both paths must still derive the same conclusions.
            st.conclusions,
            st.dl_tests,
            st.dl_tests_held,
            st.dl_rooted_spent,
            st.dl_rooted_restarts,
            st.dl_rooted_merged,
            st.dl_rooted_splits,
            st.dl_rooted_leaves,
            st.worlds_run,
        ],
        flags: [
            st.dl_over_budget,
            st.dl_counting_over,
            st.dl_rooted_over,
            st.dl_rooted_declined,
            st.dl_attempt_over,
        ],
    }
}

fn classify_arm(
    ax: &[crate::model::Axiom],
    rooted: bool,
    anchored: bool,
) -> (Outcome, anchor_probe::Census) {
    with_anchor_contradictions(anchored, || {
        let (out, seen) = anchor_probe::observe(anchored, || {
            let mut k = Classifier::of(ax);
            k.classify(&Limits {
                threads: 1,
                rooted,
                dl_work: Some(200_000),
                ..Limits::default()
            })
            .expect("a classification")
        });
        (outcome(&out), seen)
    })
}

fn fixtures(dir: &str, keep: impl Fn(&str) -> bool) -> Vec<std::path::PathBuf> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir);
    let mut v: Vec<_> = std::fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().is_some_and(|x| x == "ofn")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.contains(".hermit") && !n.contains(".konclude") && keep(n))
        })
        .collect();
    v.sort();
    v
}

/// The census of one family, summed over its files and both routes.
#[derive(Default, Debug)]
struct Sum {
    files: usize,
    runs: usize,
    anchored: anchor_probe::Census,
    scanned: anchor_probe::Census,
}

fn differential(dir: &str, keep: impl Fn(&str) -> bool) -> Sum {
    let mut sum = Sum::default();
    for path in fixtures(dir, keep) {
        let text = std::fs::read_to_string(&path).expect("fixture");
        let ax = crate::ofn_read::parse(&text)
            .unwrap_or_else(|e| panic!("parsing {}: {e:?}", path.display()))
            .axioms;
        sum.files += 1;
        for rooted in [false, true] {
            let (with, a) = classify_arm(&ax, rooted, true);
            let (without, b) = classify_arm(&ax, rooted, false);
            assert_eq!(
                with,
                without,
                "{} (rooted {rooted}) differs with the anchors",
                path.display()
            );
            assert_eq!(b.anchored_hits, 0);
            add(
                &mut sum,
                &Sum {
                    files: 0,
                    runs: 1,
                    anchored: a,
                    scanned: b,
                },
            );
        }
    }
    eprintln!("item 1525 census {dir}: {sum:?}");
    assert!(sum.files > 0, "no fixture in {dir}");
    sum
}

/// Adds the census of `from` to `to`.
fn add(to: &mut Sum, from: &Sum) {
    to.files += from.files;
    to.runs += from.runs;
    for (t, f) in [
        (&mut to.anchored, &from.anchored),
        (&mut to.scanned, &from.scanned),
    ] {
        t.read += f.read;
        t.anchored_hits += f.anchored_hits;
        t.checked += f.checked;
        t.back += f.back;
        t.conditional += f.conditional;
        t.genuine += f.genuine;
    }
}

/// Asserts what every family's census shows: both arms stored the same conditional
/// contradictions, read the same clauses in the backward pass, and the anchored searches
/// read no more than the scans. With `hits`, the oracle must also have checked answers,
/// and the family must have stored conditional contradictions and answered a search
/// from a bucket, so that the differential is not vacuous. Most generated fixtures store
/// few clauses with an empty head, and the Horn ones reach no store of Tier D, so only
/// the families that do are held to it.
fn exercised(sum: &Sum, hits: bool) {
    assert_eq!(sum.anchored.conditional, sum.scanned.conditional, "{sum:?}");
    assert_eq!(sum.anchored.back, sum.scanned.back, "{sum:?}");
    assert!(sum.anchored.read <= sum.scanned.read, "{sum:?}");
    if hits {
        assert!(sum.anchored.checked > 0, "{sum:?}");
        assert!(sum.anchored.conditional > 0, "{sum:?}");
        assert!(sum.anchored.anchored_hits > 0, "{sum:?}");
    }
}

#[test]
fn the_anchors_answer_as_the_scan_on_the_shoi_and_sroiq_fixtures() {
    let mut all = differential("dl603", |n| n.starts_with("shoi-"));
    add(
        &mut all,
        &differential("dl603", |n| n.starts_with("sroiq-")),
    );
    exercised(&all, true);
}

#[test]
fn the_anchors_answer_as_the_scan_on_the_counting_fixtures() {
    let mut all = differential("dl603", |n| n.starts_with("shq-") || n.starts_with("shiq-"));
    add(&mut all, &differential("dl603", |n| n.starts_with("sriq-")));
    exercised(&all, true);
}

#[test]
fn the_anchors_answer_as_the_scan_on_the_alc_and_shi_fixtures() {
    let all = differential("dl603", |n| {
        n.starts_with("alc-") || n.starts_with("alch-") || n.starts_with("shi-")
    });
    exercised(&all, true);
}

#[test]
fn the_anchors_answer_as_the_scan_on_the_mixed_data_and_hand_fixtures() {
    let all = differential("dl603", |n| {
        n.starts_with("mixed-") || n.starts_with("data-") || n.starts_with("hand-")
    });
    exercised(&all, false);
}

#[test]
fn the_anchors_answer_as_the_scan_on_the_horn_fixtures() {
    exercised(
        &differential("dl603", |n| {
            matches!(n, "horn-shiq-000.ofn" | "horn-sroiq-000.ofn")
        }),
        false,
    );
}

#[test]
fn the_anchors_answer_as_the_scan_on_the_rooted_fixtures() {
    let mut all = Sum::default();
    for dir in ["dl1061", "dl1220", "dl897", "dl_repair_bounds"] {
        add(&mut all, &differential(dir, |_| true));
    }
    exercised(&all, false);
}

/// The census of item 1525 over the ontologies of the directory that
/// `SPARKLES_ANCHOR_CENSUS_DIR` names, for development measurement in a release build:
/// each file classifies ordinarily, with counting and rooted, with and without the anchors,
/// and the two arms must agree. One JSON line per run reports the reads of the forward
/// searches in each arm and the clauses that the backward pass of the insertions with an
/// empty head read, which the index leaves as they were.
#[test]
#[ignore = "development census over a directory named by SPARKLES_ANCHOR_CENSUS_DIR"]
fn census_of_a_development_directory() {
    let Some(dir) = std::env::var_os("SPARKLES_ANCHOR_CENSUS_DIR") else {
        return;
    };
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("census directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    files.sort();
    // `SPARKLES_ANCHOR_CENSUS_CONFIGS`, a comma-separated list, runs only the named
    // configurations, and a file is skipped only when an ordinary run comes first
    let wanted = std::env::var("SPARKLES_ANCHOR_CENSUS_CONFIGS")
        .unwrap_or_else(|_| "ordinary,counting,rooted".to_string());
    let mut differ = Vec::new();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) =
            crate::ofn_read::parse_with(&text, crate::ofn_read::Options { skip_rules: true })
        else {
            println!(
                "{{\"file\":{:?},\"skipped\":\"parse\"}}",
                path.display().to_string()
            );
            continue;
        };
        let ax = doc.axioms;
        for (config, rooted, counting) in [
            ("ordinary", false, false),
            ("counting", false, true),
            ("rooted", true, false),
        ] {
            if !wanted.split(',').any(|w| w == config) {
                continue;
            }
            let arm = |anchored: bool| {
                with_anchor_contradictions(anchored, || {
                    let started = std::time::Instant::now();
                    let (out, seen) = anchor_probe::observe(false, || {
                        let mut k = Classifier::of(&ax);
                        k.classify(&Limits {
                            threads: 1,
                            rooted,
                            counting,
                            dl_work: Some(524_288),
                            deadline: Some(started + std::time::Duration::from_secs(20)),
                            ..Limits::default()
                        })
                    });
                    let ms = started.elapsed().as_secs_f64() * 1000.0;
                    let work = out.as_ref().ok().map(|o| o.stats.dl_work);
                    (out.ok().map(|o| outcome(&o)), seen, ms, work)
                })
            };
            let (a, sa, ma, work) = arm(true);
            // a file whose first run took no clause of Tier D and stored none has no store
            // to search
            if config == "ordinary"
                && a.as_ref()
                    .is_some_and(|o| o.counts[0] == 0 && o.counts[2] == 0)
            {
                println!(
                    "{{\"file\":{:?},\"skipped\":\"no Tier D store\",\"ms\":{ma:.1}}}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
                );
                break;
            }
            let (b, sb, mb, _) = arm(false);
            let same = a == b;
            // a run that met the deadline stops where its timing put it
            if !same && ma < 18_000.0 && mb < 18_000.0 {
                differ.push(format!("{} {config}", path.display()));
            }
            let st = a
                .as_ref()
                .zip(work)
                .map(|(o, w)| (o.complete, o.counts[2], w));
            println!(
                "{{\"file\":{:?},\"config\":\"{config}\",\"same\":{same},\"complete_stored_work\":\"{st:?}\",\
                 \"anchored_ms\":{ma:.1},\"scan_ms\":{mb:.1},\"anchored_read\":{},\"scan_read\":{},\
                 \"anchored_hits\":{},\"back\":{},\"conditional\":{},\"genuine\":{}}}",
                path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                sa.read,
                sb.read,
                sa.anchored_hits,
                sa.back,
                sa.conditional,
                sa.genuine,
            );
        }
    }
    assert!(differ.is_empty(), "the arms differ on {differ:?}");
}
