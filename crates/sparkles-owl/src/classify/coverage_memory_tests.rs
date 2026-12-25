//! The modules' pass of a run that left axioms out admits its index, its extractions and
//! its lists of axioms and classes against the run's memory budget and the pool's grant,
//! as the saturation is admitted (roadmap item 1277). Each test runs the pass through
//! [`AdmittedClassification::cover`] or [`Classification::cover`] and reads what the
//! counting allocator saw, what the limit refused and what the pool was charged.

use super::numeric::tests::measure;
use super::*;
use crate::transform::EXTRACTION_POLLS;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `n` classes in a shallow hierarchy with long IRIs, and one axiom outside OWL 2 EL that
/// a run with the EL rules alone leaves out. The classes under `:D0` reach it.
fn ontology(n: usize, pad: usize) -> Vec<AxiomKind> {
    let pad = "q".repeat(pad);
    let mut text = format!("Prefix(:=<urn:cov1277-{pad}:>)\nOntology(\n");
    for i in 0..n {
        text.push_str(&format!("SubClassOf(:C{i} :D{})\n", i % 50));
    }
    text.push_str("SubClassOf(:D0 ObjectUnionOf(:U :V))\n)");
    crate::ofn_read::parse(&text)
        .expect("test ontology")
        .axioms
        .into_iter()
        .map(|a| a.kind)
        .collect()
}

fn deferred(max_memory: Option<usize>, partial: bool) -> Limits {
    Limits {
        threads: 1,
        el_only: true,
        cover_later: true,
        partial,
        max_memory,
        ..Limits::default()
    }
}

/// What an unbounded pass over `kinds` holds: the run's held estimate and peak before the
/// pass, the allocator's peak during it, and the answer.
struct Unbounded {
    held: usize,
    peak_before: usize,
    sample: super::numeric::tests::Sample,
    out: Classification,
}

fn unbounded(kinds: &[&AxiomKind]) -> Unbounded {
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(kinds, None, &deferred(None, false))
        .unwrap();
    assert_eq!(sat.excluded().len(), 1);
    let held = admitted.classification().stats.memory;
    let peak_before = admitted.classification().stats.peak_memory;
    let excluded = sat.excluded().to_vec();
    let (r, sample) = measure(|| admitted.cover(kinds, &excluded, None));
    r.unwrap();
    Unbounded {
        held,
        peak_before,
        sample,
        out: admitted.into_classification(),
    }
}

/// The peak the run reports covers every byte the allocator saw the pass hold, and stays
/// within a fiftieth of it.
#[test]
fn the_pass_charges_what_it_holds() {
    let kinds = ontology(400, 256);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let u = unbounded(&kinds);
    let real = u.sample.peak;
    let list = Classification::incomplete_vec_bytes(&u.out.incomplete);
    assert!(!u.out.incomplete.is_empty() && !u.out.has_all_taxonomy_classes());
    assert_eq!(u.out.stats.memory, u.held + list);
    // the pass holds far more than the list it answers
    assert!(real > 2 * list, "real {real}, list {list}");
    assert!(
        u.out.stats.peak_memory >= u.held + real,
        "the run's peak {} undercounts the pass's {real} beside {}",
        u.out.stats.peak_memory,
        u.held
    );
    let charged = u.out.stats.coverage_memory;
    assert!(
        charged >= real.saturating_sub(list) && charged <= real + real / 50 + 1024,
        "the pass charged {charged} for {real}"
    );
    assert!(u.peak_before < u.held + real);
}

/// A limit that the answer's list fits but the pass's state does not refuses the pass
/// with the peak it would reach, and leaves the answer, the held estimate and the heap as
/// they were, so that the refusal can repeat with the same numbers.
#[test]
fn a_limit_below_the_pass_refuses_it_and_holds_nothing() {
    let kinds = ontology(400, 256);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let u = unbounded(&kinds);
    let cap = u.held + u.sample.peak - 1;
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(&kinds, None, &deferred(Some(cap), false))
        .expect("the saturation fits below the pass");
    assert_eq!(admitted.classification().stats.memory, u.held);
    let excluded = sat.excluded().to_vec();
    for _ in 0..2 {
        let (r, sample) = measure(|| admitted.cover(&kinds, &excluded, None));
        assert!(
            matches!(r, Err(Error::Memory { limit, used }) if limit == cap && used > cap),
            "{r:?}"
        );
        assert_eq!(sample.live, 0, "a refused pass left {sample:?}");
        let out = admitted.classification();
        assert_eq!(out.stats.memory, u.held);
        assert!(out.incomplete.is_empty() && out.complete_for_taken);
        assert!(!out.stats.coverage_stopped && !out.stats.coverage_over);
        assert!(out.stats.peak_memory <= cap);
    }
}

/// The same refusal through a pool's grant: the pool is never asked past its budget, and
/// what it was charged stays within the run's reported peak.
#[test]
fn a_pool_below_the_pass_refuses_it() {
    let kinds = ontology(400, 256);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let u = unbounded(&kinds);
    let budget = u.held + u.sample.peak - 1;
    let used = Arc::new(AtomicUsize::new(0));
    let pool = used.clone();
    let limits = Limits {
        charge: Some(Arc::new(move |bytes| {
            let prev = pool.load(Ordering::Relaxed);
            if prev.saturating_add(bytes) > budget {
                return false;
            }
            pool.store(prev + bytes, Ordering::Relaxed);
            true
        })),
        ..deferred(None, false)
    };
    let mut sat = Saturation::new();
    let mut admitted = sat.classify_admitted(&kinds, None, &limits).unwrap();
    let excluded = sat.excluded().to_vec();
    assert!(matches!(
        admitted.cover(&kinds, &excluded, None),
        Err(Error::Memory { used, .. }) if used > budget
    ));
    let charged = used.load(Ordering::Relaxed);
    assert!(charged <= budget);
    assert!(charged <= admitted.classification().stats.peak_memory);
    assert_eq!(admitted.classification().stats.memory, u.held);
}

/// A partial run answers a refused pass as a stopped one: every class incomplete, the
/// consistency unknown and `coverage_stopped` set, once the pass's state is freed, and
/// fails only when the full list is refused too.
#[test]
fn a_partial_run_answers_a_refused_pass_as_stopped() {
    let kinds = ontology(400, 256);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let u = unbounded(&kinds);
    let mut sat = Saturation::new();
    let full = sat
        .classify_admitted(&kinds, None, &deferred(None, true))
        .unwrap()
        .classification()
        .all_incomplete_bytes()
        .1;
    let cap = u.held + u.sample.peak - 1;
    assert!(
        u.held + full <= cap,
        "the full list {full} must fit under {cap}"
    );
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(&kinds, None, &deferred(Some(cap), true))
        .unwrap();
    let excluded = sat.excluded().to_vec();
    assert_eq!(admitted.cover(&kinds, &excluded, None).unwrap(), None);
    let out = admitted.classification();
    assert!(out.stats.coverage_stopped && !out.complete && out.complete_for_taken);
    assert_eq!(out.consistency, Consistency::Unknown);
    assert!(out.has_all_taxonomy_classes());
    assert_eq!(out.stats.memory, u.held + full);
    assert!(out.stats.peak_memory <= cap);

    // below the full list, the fallback is refused too
    let cap = u.held + full - 1;
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(&kinds, None, &deferred(Some(cap), true))
        .unwrap();
    let excluded = sat.excluded().to_vec();
    assert!(matches!(
        admitted.cover(&kinds, &excluded, None),
        Err(Error::Memory { limit, used }) if limit == cap && used == u.held + full
    ));
    let out = admitted.classification();
    assert_eq!(out.stats.memory, u.held);
    assert!(out.incomplete.is_empty());
}

/// The pass's index polls the deadline and the cancellation as it is built: with no work
/// allowed to the extractions, which then poll nothing, a cancellation still stops the
/// pass, and so does a deadline that has passed.
#[test]
fn the_index_polls_the_stop() {
    let kinds = ontology(9000, 0);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let armed = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let (a, p) = (armed.clone(), polls.clone());
    let limits = Limits {
        coverage_work: Some(0),
        cancelled: Some(Arc::new(move || {
            if a.load(Ordering::Relaxed) {
                p.fetch_add(1, Ordering::Relaxed);
                true
            } else {
                false
            }
        })),
        ..deferred(None, false)
    };
    let mut sat = Saturation::new();
    let mut admitted = sat.classify_admitted(&kinds, None, &limits).unwrap();
    let held = admitted.classification().stats.memory;
    let excluded = sat.excluded().to_vec();
    armed.store(true, Ordering::Relaxed);
    let (r, sample) = measure(|| admitted.cover(&kinds, &excluded, None));
    assert_eq!(r.unwrap(), None);
    assert_eq!(polls.load(Ordering::Relaxed), 1);
    let out = admitted.into_classification();
    assert!(out.stats.coverage_stopped && !out.stats.coverage_over);
    assert_eq!(out.consistency, Consistency::Unknown);
    assert!(out.has_all_taxonomy_classes());
    // nothing of the pass is left but the full list
    assert_eq!(
        out.stats.memory,
        held + Classification::incomplete_vec_bytes(&out.incomplete)
    );
    assert!(sample.live <= Classification::incomplete_vec_bytes(&out.incomplete));

    // a deadline that has passed, through the unadmitted pass
    let mut sat = Saturation::new();
    let mut out = sat.classify(&kinds, None, &deferred(None, false)).unwrap();
    let late = Limits {
        coverage_work: Some(0),
        deadline: Some(Instant::now()),
        ..deferred(None, false)
    };
    assert_eq!(out.cover(&kinds, sat.excluded(), None, &late), None);
    assert!(out.stats.coverage_stopped && !out.stats.coverage_over);
}

/// A cancellation at a poll of the pass, in the index or in the extractions, leaves
/// every class incomplete and frees the pass's state.
#[test]
fn a_stop_at_any_poll_frees_the_pass() {
    let kinds = ontology(9000, 0);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let count = |stop_at: Option<usize>| {
        let armed = Arc::new(AtomicBool::new(false));
        let polls = Arc::new(AtomicUsize::new(0));
        // the last poll of the index and of the scans before the extractions
        let before = Arc::new(AtomicUsize::new(0));
        let (a, p, b) = (armed.clone(), polls.clone(), before.clone());
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                if !a.load(Ordering::Relaxed) {
                    return false;
                }
                let n = p.fetch_add(1, Ordering::Relaxed) + 1;
                if !EXTRACTION_POLLS.get() {
                    b.store(n, Ordering::Relaxed);
                }
                stop_at.is_some_and(|k| n >= k)
            })),
            ..deferred(None, false)
        };
        let mut sat = Saturation::new();
        let mut admitted = sat.classify_admitted(&kinds, None, &limits).unwrap();
        let held = admitted.classification().stats.memory;
        let excluded = sat.excluded().to_vec();
        armed.store(true, Ordering::Relaxed);
        let (r, sample) = measure(|| admitted.cover(&kinds, &excluded, None));
        assert_eq!(r.unwrap(), None);
        let out = admitted.into_classification();
        let list = Classification::incomplete_vec_bytes(&out.incomplete);
        assert_eq!(out.stats.memory, held + list);
        assert!(sample.live <= list, "{sample:?} beside a list of {list}");
        let polls = polls.load(Ordering::Relaxed);
        (polls, before.load(Ordering::Relaxed), out)
    };
    let (total, before, done) = count(None);
    assert!(!done.stats.coverage_stopped);
    // The index polls first and the extractions after it, and the test stops in both. Any
    // seven polls in a row hold one that it stops at.
    assert!(
        before > 64 && total > before + 7,
        "{total} polls, {before} before the last extractions"
    );
    // The pass polls about 2,900 times, mostly inside the same few loops. The test stops at
    // each of the first and last 64 polls and at every seventh between them, and
    // SPARKLES_EVERY_STOP=1 makes it stop at every poll.
    let every = std::env::var_os("SPARKLES_EVERY_STOP").is_some();
    for k in (1..=total).filter(|k| every || *k <= 64 || *k + 64 > total || k % 7 == 0) {
        let (_, _, out) = count(Some(k));
        assert!(out.stats.coverage_stopped, "a stop at poll {k} of {total}");
        assert_eq!(out.consistency, Consistency::Unknown);
        assert!(out.has_all_taxonomy_classes());
    }
}

/// The meter's estimate of the pass, read beside the allocator inside the pass itself:
/// its peak covers the allocator's and stays within a fiftieth of it, and what it still
/// counts when the pass returns is the list it answers, to the byte.
#[test]
fn the_meter_is_tight_against_the_allocator() {
    for (n, pad) in [(400, 256), (3000, 8), (50, 0), (20000, 40)] {
        let kinds = ontology(n, pad);
        let kinds: Vec<&AxiomKind> = kinds.iter().collect();
        let mut sat = Saturation::new();
        let out = sat.classify(&kinds, None, &deferred(None, false)).unwrap();
        let left: Vec<&AxiomKind> = sat.excluded().iter().map(|e| &e.axiom).collect();
        let ((c, peak, live), sample) = measure(|| {
            let meter = crate::transform::Meter::new(None);
            let classes = by_depth(&out.taxonomy, &meter).unwrap();
            let c = crate::transform::coverage_refs(
                &kinds,
                &left,
                true,
                classes,
                usize::MAX,
                &|| false,
                &meter,
            )
            .unwrap();
            (c, meter.peak(), meter.live())
        });
        assert!(!c.incomplete.is_empty());
        assert!(
            peak >= sample.peak && peak <= sample.peak + sample.peak / 50 + 1024,
            "{n}x{pad}: the meter's peak {peak} against the allocator's {}",
            sample.peak
        );
        // the pass's state is freed, and the meter counts the list it answers, which is
        // all the allocator still sees
        assert_eq!(
            live,
            c.incomplete.capacity() * std::mem::size_of::<&Class>(),
            "{n}x{pad}"
        );
        assert_eq!(live, sample.live, "{n}x{pad}");
        drop(c);
    }
}

/// The meter covers the allocator on every axiom shape of the 640 cases of roadmap item
/// 603, with the first and with the last logical axiom left out, which reach the
/// extractions' layers in different orders.
#[test]
fn the_meter_covers_the_allocator_on_the_dl603_cases() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dl603");
    let mut cases: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".ofn") && n.matches('.').count() == 1)
        })
        .collect();
    cases.sort();
    assert_eq!(cases.len(), 640);
    for case in &cases {
        let doc = crate::ofn_read::parse(&std::fs::read_to_string(case).unwrap()).unwrap();
        let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let classes: Vec<&Class> = doc
            .axioms
            .iter()
            .filter_map(|a| match &a.kind {
                AxiomKind::Declaration(Entity::Class(c)) => Some(c),
                _ => None,
            })
            .collect();
        let logical: Vec<&AxiomKind> = kinds
            .iter()
            .copied()
            .filter(|k| logical(k) && !matches!(k, AxiomKind::Declaration(_)))
            .collect();
        for left in [logical.first(), logical.last()].into_iter().flatten() {
            let left = [*left];
            let ((peak, ok), sample) = measure(|| {
                let meter = crate::transform::Meter::new(None);
                let mut v = Vec::with_capacity(classes.len());
                v.extend(classes.iter().copied());
                assert!(meter.grow(std::mem::size_of_val(v.as_slice())));
                let c = crate::transform::coverage_refs(
                    &kinds,
                    &left,
                    true,
                    v,
                    usize::MAX,
                    &|| false,
                    &meter,
                );
                (meter.peak(), c.is_ok())
            });
            assert!(ok);
            assert!(
                peak >= sample.peak,
                "{}: the meter's peak {peak} undercounts the allocator's {}",
                case.display(),
                sample.peak
            );
        }
    }
}

fn parse(text: &str) -> Vec<AxiomKind> {
    crate::ofn_read::parse(text)
        .expect("test ontology")
        .axioms
        .into_iter()
        .map(|a| a.kind)
        .collect()
}

/// The named subclasses of a set of axioms, as a list of classes for the pass.
fn subclasses(kinds: &[&AxiomKind]) -> Vec<Class> {
    kinds
        .iter()
        .filter_map(|k| match k {
            AxiomKind::SubClassOf(ClassExpression::Class(c), _) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

/// The walk of an axiom is admitted before it allocates: with a wide axiom first and the
/// meter refusing the first growth after the index's arrays, the allocator sees nothing
/// that the meter had not admitted, and the pass frees what it held.
#[test]
fn the_walk_of_a_wide_axiom_is_admitted_before_it_allocates() {
    let pad = "w".repeat(64);
    let mut text = format!("Prefix(:=<urn:wide1277-{pad}:>)\nOntology(\nDisjointClasses(");
    for i in 0..3000 {
        text.push_str(&format!(":W{i} "));
    }
    text.push_str(")\n");
    for i in 0..50 {
        text.push_str(&format!("SubClassOf(:C{i} :D0)\n"));
    }
    text.push_str("SubClassOf(:D0 ObjectUnionOf(:U :V))\n)");
    let kinds = parse(&text);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    assert!(matches!(kinds[0], AxiomKind::DisjointClasses(_)));
    let left = [*kinds.last().unwrap()];
    let classes = subclasses(&kinds);
    let calls = Cell::new(0usize);
    // the list of classes, then the index's arrays, then nothing more
    let admit = |_: usize| {
        calls.set(calls.get() + 1);
        calls.get() <= 2
    };
    let meter = crate::transform::Meter::new(Some(&admit));
    let refs: Vec<&Class> = classes.iter().collect();
    let given = std::mem::size_of_val(refs.as_slice());
    assert!(meter.grow(given));
    let (r, sample) = measure(|| {
        crate::transform::coverage_refs(&kinds, &left, true, refs, usize::MAX, &|| false, &meter)
    });
    assert_eq!(r, Err(crate::transform::Stopped::Memory));
    assert_eq!(calls.get(), 3, "the walk's admission is the third");
    assert!(
        sample.peak <= meter.peak() - given,
        "the pass allocated {} past the {} it was admitted",
        sample.peak,
        meter.peak() - given
    );
    assert_eq!(sample.live, 0);
    assert_eq!(meter.live(), 0);
}

/// The scratch bound of a literal's check covers what the check allocates, for the
/// shapes of XML literal that hold the most: deep nesting, many attributes on one tag
/// and nested namespace declarations, and for base64 and a date-time.
#[test]
fn a_literal_check_stays_within_its_scratch_bound() {
    let xml = crate::vocab::RDF_XML_LITERAL;
    let xsd = |l: &str| format!("{}{l}", crate::vocab::XSD);
    let deep = format!("{}{}", "<a>".repeat(20_000), "</a>".repeat(20_000));
    let mut wide = String::from("<a");
    for i in 0..3000 {
        wide.push_str(&format!(" b{i}='v'"));
    }
    wide.push_str("/>");
    let mut prefixed = String::new();
    for i in 0..2000 {
        prefixed.push_str(&format!(
            "<p{i}:e xmlns:p{i}='urn:ns:&#x41;{i}' p{i}:q='x' r='&#x20;'>"
        ));
    }
    for i in (0..2000).rev() {
        prefixed.push_str(&format!("</p{i}:e>"));
    }
    let mut default = String::new();
    for i in 0..2000 {
        default.push_str(&format!("<e xmlns='urn:d:{}'>", i % 7));
    }
    default.push_str(&"</e>".repeat(2000));
    // the same shapes in exclusive canonical form (item 663), whose value the
    // canonicalizer borrows after reading them to the end
    let mut names: Vec<String> = (0..3000).map(|i| format!("b{i}")).collect();
    names.sort();
    let mut wide_c = String::from("<a");
    for n in &names {
        wide_c.push_str(&format!(" {n}=\"v\""));
    }
    wide_c.push_str("></a>");
    let mut prefixed_c = String::new();
    for i in 0..2000 {
        prefixed_c.push_str(&format!(
            "<p{i}:e xmlns:p{i}=\"urn:ns:A{i}\" r=\" \" p{i}:q=\"x\">"
        ));
    }
    for i in (0..2000).rev() {
        prefixed_c.push_str(&format!("</p{i}:e>"));
    }
    let mut default_c = String::new();
    for i in 0..2000 {
        default_c.push_str(&format!("<e xmlns=\"urn:d:{}\">", i % 7));
    }
    default_c.push_str(&"</e>".repeat(2000));
    let base64 = "QUJD ".repeat(20_000);
    let base64 = base64.trim_end();
    let cases = [
        (xml.to_string(), deep.as_str(), true),
        // noncanonical shapes are outside the strict lexical space (item 1743), and the
        // check and their canonical form stay within the same bound
        (xml.to_string(), wide.as_str(), false),
        (xml.to_string(), prefixed.as_str(), false),
        (xml.to_string(), default.as_str(), false),
        (xml.to_string(), wide_c.as_str(), true),
        (xml.to_string(), prefixed_c.as_str(), true),
        (xml.to_string(), default_c.as_str(), true),
        (xsd("base64Binary"), base64, true),
        (xsd("dateTime"), "2026-11-27T10:00:00Z", true),
        (xsd("string"), "plain", true),
    ];
    for (datatype, lex, expected) in &cases {
        let (ok, sample) = measure(|| crate::datatypes::lexical(datatype, lex));
        assert_eq!(
            ok,
            Some(*expected),
            "{datatype} {}",
            &lex[..lex.len().min(40)]
        );
        let bound = crate::datatypes::lexical_scratch(datatype, lex);
        assert!(
            sample.peak <= bound,
            "{datatype} {}: the check held {} past its bound {bound}",
            &lex[..lex.len().min(40)],
            sample.peak
        );
        if datatype == crate::vocab::RDF_XML_LITERAL {
            // the value is the canonical form, computed within the same bound
            let (value, sample) =
                measure(|| crate::datatypes::xml_literal_value(lex).map(|v| v.len()));
            assert!(value.is_some(), "{}", &lex[..lex.len().min(40)]);
            assert!(
                sample.peak <= bound,
                "{}: the value held {} past its bound {bound}",
                &lex[..lex.len().min(40)],
                sample.peak
            );
        }
    }
}

/// The locality checks of the extractions never check a literal again, and the index's
/// check of it is admitted: the meter's peak covers the allocator's on an ontology whose
/// one large XML literal the extractions take.
#[test]
fn a_literal_is_checked_once_within_the_meter() {
    let deep = format!("{}{}", "<a>".repeat(20_000), "</a>".repeat(20_000));
    let mut text = String::from("Prefix(:=<urn:lit1277:>)\nOntology(\n");
    for i in 0..20 {
        text.push_str(&format!("SubClassOf(:C{i} :D0)\n"));
    }
    text.push_str(&format!(
        "DataPropertyAssertion(:p :i \"{deep}\"^^<{}>)\n",
        crate::vocab::RDF_XML_LITERAL
    ));
    text.push_str("SubClassOf(:D0 ObjectUnionOf(:U :V))\n)");
    let kinds = parse(&text);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, AxiomKind::DataPropertyAssertion(..)))
    );
    let left = [*kinds.last().unwrap()];
    let classes = subclasses(&kinds);
    let ((peak, ok), sample) = measure(|| {
        let meter = crate::transform::Meter::new(None);
        let mut v: Vec<&Class> = Vec::with_capacity(classes.len());
        v.extend(classes.iter());
        assert!(meter.grow(std::mem::size_of_val(v.as_slice())));
        let c =
            crate::transform::coverage_refs(&kinds, &left, true, v, usize::MAX, &|| false, &meter);
        (meter.peak(), c.is_ok())
    });
    assert!(ok);
    assert!(
        peak >= sample.peak,
        "the meter's peak {peak} undercounts the allocator's {}",
        sample.peak
    );
}

/// The first poll of the pass comes while the index counts the axioms, before it admits
/// anything, so a stop that is already armed costs no index.
#[test]
fn the_first_poll_comes_before_the_index_admits_anything() {
    let kinds = ontology(9000, 0);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let mut sat = Saturation::new();
    let out = sat.classify(&kinds, None, &deferred(None, false)).unwrap();
    let left: Vec<&AxiomKind> = sat.excluded().iter().map(|e| &e.axiom).collect();
    let meter = crate::transform::Meter::new(None);
    let classes = by_depth(&out.taxonomy, &meter).unwrap();
    let before = meter.peak();
    let first = Cell::new(None);
    let stop = || {
        if first.get().is_none() {
            first.set(Some(meter.peak()));
        }
        true
    };
    let r =
        crate::transform::coverage_refs(&kinds, &left, true, classes, usize::MAX, &stop, &meter);
    assert_eq!(r, Err(crate::transform::Stopped::Caller));
    assert_eq!(first.get(), Some(before));
    assert_eq!(meter.live(), 0);
}

/// An armed stop wins over a limit that would refuse the index's arrays: the pass answers
/// as stopped, not with the refusal, since it polls before it admits them.
#[test]
fn an_armed_stop_comes_before_the_index_refusal() {
    let kinds = ontology(9000, 0);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let mut sat = Saturation::new();
    let free = sat
        .classify_admitted(&kinds, None, &deferred(None, false))
        .unwrap();
    let held = free.classification().stats.memory;
    let full = free.classification().all_incomplete_bytes().1;
    // the index's arrays alone hold more than the full list
    let arrays = kinds.len()
        * (std::mem::size_of::<Option<u32>>()
            + std::mem::size_of::<&AxiomKind>()
            + std::mem::size_of::<Vec<u32>>()
            + std::mem::size_of::<Option<Vec<Vec<u32>>>>());
    assert!(arrays > full, "arrays {arrays}, full list {full}");
    let cap = held + full;
    let limits = Limits {
        cancelled: Some(Arc::new(|| true)),
        ..deferred(Some(cap), false)
    };
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(&kinds, None, &deferred(Some(cap), false))
        .unwrap();
    admitted.limits = limits;
    let excluded = sat.excluded().to_vec();
    assert_eq!(admitted.cover(&kinds, &excluded, None).unwrap(), None);
    let out = admitted.classification();
    assert!(out.stats.coverage_stopped);
    assert!(out.has_all_taxonomy_classes());
    assert_eq!(out.stats.memory, held + full);
}

/// On an ontology below the first periodic poll, an armed stop still wins over a limit
/// that refuses the pass's scratch but admits the full list, with `partial` off: the pass
/// polls when it starts. The stopped answer is the one an unlimited run gives.
#[test]
fn an_armed_stop_on_a_small_ontology_comes_before_any_refusal() {
    let kinds = ontology(200, 0);
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    assert!(kinds.len() < 4096);
    let mut sat = Saturation::new();
    let free = sat
        .classify_admitted(&kinds, None, &deferred(None, false))
        .unwrap();
    let held = free.classification().stats.memory;
    let full = free.classification().all_incomplete_bytes().1;
    let cap = held + full;
    let run = |cap: Option<usize>, armed: bool| {
        let polls = Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let mut sat = Saturation::new();
        let mut admitted = sat
            .classify_admitted(&kinds, None, &deferred(cap, false))
            .unwrap();
        admitted.limits = Limits {
            cancelled: Some(Arc::new(move || {
                p.fetch_add(1, Ordering::Relaxed);
                armed
            })),
            ..deferred(cap, false)
        };
        let excluded = sat.excluded().to_vec();
        let r = admitted.cover(&kinds, &excluded, None);
        (
            r,
            admitted.into_classification(),
            polls.load(Ordering::Relaxed),
        )
    };
    // unarmed, the cap refuses the pass's scratch
    let (r, _, _) = run(Some(cap), false);
    assert!(
        matches!(r, Err(Error::Memory { limit, used }) if limit == cap && used > cap),
        "{r:?}"
    );
    // armed, the pass stops at its first poll and answers the full list
    let (r, capped, polls) = run(Some(cap), true);
    assert_eq!(r.unwrap(), None);
    assert_eq!(polls, 1);
    assert!(capped.stats.coverage_stopped && !capped.stats.coverage_over);
    assert!(!capped.complete && capped.complete_for_taken);
    assert_eq!(capped.consistency, Consistency::Unknown);
    assert!(capped.has_all_taxonomy_classes());
    assert_eq!(capped.stats.memory, held + full);
    assert!(capped.stats.peak_memory <= cap);
    // the same stopped answer with no limit
    let (r, unlimited, polls) = run(None, true);
    assert_eq!(r.unwrap(), None);
    assert_eq!(polls, 1);
    assert!(unlimited.stats.coverage_stopped && !unlimited.stats.coverage_over);
    assert_eq!(unlimited.consistency, Consistency::Unknown);
    assert_eq!(unlimited.incomplete, capped.incomplete);
    assert_eq!(unlimited.stats.memory, held + full);
}

/// Declaration-only classes with long IRIs, which the pass's index never holds, and an
/// excluded axiom over `owl:Thing`, which makes the pass answer every class. Its list of
/// classes then costs far more than the pass's scratch.
fn every_class_ontology() -> Vec<AxiomKind> {
    let pad = "z".repeat(512);
    let mut text = format!("Prefix(:=<urn:pm1277-{pad}:>)\nOntology(\n");
    for i in 0..300 {
        text.push_str(&format!("Declaration(Class(:Z{i}))\n"));
    }
    text.push_str("SubClassOf(owl:Thing ObjectUnionOf(:B :C))\nSubClassOf(:X :Y)\n)");
    parse(&text)
}

/// A partial run whose pass answers every class falls back to the stopped answer when the
/// pass's list cannot be merged beside the full list, and fails only when the full list
/// does not fit either.
#[test]
fn a_partial_run_falls_back_when_the_merge_is_refused() {
    let kinds = every_class_ontology();
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let mut sat = Saturation::new();
    let mut free = sat
        .classify_admitted(&kinds, None, &deferred(None, true))
        .unwrap();
    let held = free.classification().stats.memory;
    let full = free.classification().all_incomplete_bytes().1;
    let excluded = sat.excluded().to_vec();
    assert_eq!(excluded.len(), 1);
    free.cover(&kinds, &excluded, None).unwrap();
    let out = free.classification();
    assert!(out.has_all_taxonomy_classes() && !out.stats.coverage_stopped);
    let k = out.stats.coverage_memory;
    assert!(k < full, "scratch {k}, full list {full}");
    assert_eq!(out.stats.memory, held + full);
    // the merge holds the pass's list beside the full list
    assert!(out.stats.peak_memory > held + full);

    // at the full list exactly, the pass fits and the merge does not, so the run answers
    // as stopped
    let cap = held + full;
    assert!(held + k <= cap);
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(&kinds, None, &deferred(Some(cap), true))
        .unwrap();
    let excluded = sat.excluded().to_vec();
    assert_eq!(admitted.cover(&kinds, &excluded, None).unwrap(), None);
    let out = admitted.classification();
    assert!(out.stats.coverage_stopped && !out.complete && out.complete_for_taken);
    assert_eq!(out.consistency, Consistency::Unknown);
    assert!(out.has_all_taxonomy_classes());
    assert_eq!(out.stats.memory, held + full);
    assert!(out.stats.peak_memory <= cap);

    // a strict run at the same limit fails with the merge's refusal
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(&kinds, None, &deferred(Some(cap), false))
        .unwrap();
    let excluded = sat.excluded().to_vec();
    assert!(matches!(
        admitted.cover(&kinds, &excluded, None),
        Err(Error::Memory { limit, used }) if limit == cap && used > cap
    ));
    assert_eq!(admitted.classification().stats.memory, held);

    // a byte below, the full list is refused too
    let cap = held + full - 1;
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(&kinds, None, &deferred(Some(cap), true))
        .unwrap();
    let excluded = sat.excluded().to_vec();
    assert!(matches!(
        admitted.cover(&kinds, &excluded, None),
        Err(Error::Memory { limit, used }) if limit == cap && used == held + full
    ));
    let out = admitted.classification();
    assert_eq!(out.stats.memory, held);
    assert!(out.incomplete.is_empty());
}

/// Many incomplete classes with short IRIs, which the pass answers, and two complete ones
/// that a later growth adds.
fn short_subset_ontology() -> Vec<AxiomKind> {
    let mut text = String::from("Prefix(:=<urn:r:>)\nOntology(\n");
    for i in 0..400 {
        text.push_str(&format!("SubClassOf(:C{i} :D0)\n"));
    }
    text.push_str("SubClassOf(:D0 ObjectUnionOf(:U :V))\nSubClassOf(:P :Q)\n)");
    parse(&text)
}

fn short_subset() -> AdmittedClassification {
    let kinds = short_subset_ontology();
    let kinds: Vec<&AxiomKind> = kinds.iter().collect();
    let mut sat = Saturation::new();
    let mut admitted = sat
        .classify_admitted(&kinds, None, &deferred(None, false))
        .unwrap();
    let excluded = sat.excluded().to_vec();
    admitted.cover(&kinds, &excluded, None).unwrap();
    let out = admitted.classification();
    assert!(out.incomplete.len() >= 400 && !out.has_all_taxonomy_classes());
    // the list fills its buffer, so the next growth moves it
    assert_eq!(out.incomplete.len(), out.incomplete.capacity());
    admitted
}

/// A growth of a long list by a few short IRIs moves the list's old buffer beside the new
/// one, which the run's peak counts, on the way to the full list.
#[test]
fn the_full_list_counts_the_old_buffer_it_moves() {
    let mut admitted = short_subset();
    let cl = &mut admitted.classification;
    let before = cl.stats.memory;
    cl.stats.peak_memory = before;
    let subset = Classification::incomplete_vec_bytes(&cl.incomplete);
    let full = cl.all_incomplete_bytes().1;
    let limits = admitted.limits.clone();
    let admission = &mut admitted.admission;
    let (r, sample) = measure(|| cl.admit_all_incomplete(&limits, Some(admission)));
    r.unwrap();
    assert!(cl.has_all_taxonomy_classes());
    let grown = cl.stats.peak_memory - before;
    assert!(
        grown >= sample.peak,
        "the run's peak grew by {grown} for an allocator peak of {}",
        sample.peak
    );
    // what the run holds after the growth is the full list, without the old buffer
    assert_eq!(cl.stats.memory, before - subset + full);
}

/// The same for a merge of the pass's list into a list that a previous pass answered.
#[test]
fn a_merge_counts_the_old_buffer_it_moves() {
    let mut admitted = short_subset();
    let cl = &mut admitted.classification;
    let before = cl.stats.memory;
    cl.stats.peak_memory = before;
    let incoming: Vec<&Class> = cl
        .taxonomy
        .classes()
        .filter(|c| cl.incomplete.binary_search(c).is_err())
        .take(2)
        .collect();
    assert_eq!(incoming.len(), 2);
    let added: usize = incoming
        .iter()
        .map(|c| std::mem::size_of::<Class>() + c.as_str().len())
        .sum();
    let limits = admitted.limits.clone();
    let admission = &mut admitted.admission;
    let (r, sample) = measure(|| {
        admit_and_merge_incomplete(
            &mut cl.incomplete,
            &cl.taxonomy,
            &mut cl.stats,
            &limits,
            Some(admission),
            incoming,
        )
    });
    r.unwrap();
    let grown = cl.stats.peak_memory - before;
    assert!(
        grown >= sample.peak,
        "the run's peak grew by {grown} for an allocator peak of {}",
        sample.peak
    );
    assert_eq!(cl.stats.memory, before + added);
}
